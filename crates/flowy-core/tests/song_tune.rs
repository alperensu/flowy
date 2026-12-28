//! Şarkıya özel hız ve ton: uygulanır, sonraki şarkıda genel değer döner, unutulur; boşluksuz
//! ve üst üste geçişte gelen şarkı kendi değerini alır.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use flowy_audio::{PlayerCommand, PlayerEvent, Tune};
use flowy_core::{AppCommand, AudioSettings, Controller, ControllerHandle, CoreEvent, QueueSource};
use flowy_store::{SongTune, Store};

struct Rig {
    h: ControllerHandle,
    ev: crossbeam_channel::Receiver<CoreEvent>,
    player: crossbeam_channel::Sender<PlayerEvent>,
    sink: Arc<RecordingSink>,
    store: Store,
}

fn rig(store: Store) -> Rig {
    let sink = Arc::new(RecordingSink::default());
    let (player, player_rx) = crossbeam_channel::unbounded();
    sink.set_auto_ack(Some(player.clone()));
    let (h, ev) = Controller::new_with_sink(
        Arc::new(FakeMeta),
        FakeAudio::new(),
        Arc::new(FakeLyrics),
        sink.clone(),
        player_rx,
        store.clone(),
    );
    Rig {
        h,
        ev,
        player,
        sink,
        store,
    }
}

fn speed(v: f32) -> Tune {
    Tune {
        speed: v,
        ..Tune::default()
    }
}

fn stored(v: f32) -> SongTune {
    SongTune {
        speed: v,
        pitch_semitones: 0.0,
        preserve_pitch: true,
    }
}

impl Rig {
    fn play(&self, ids: &[&str]) {
        self.h.send(AppCommand::PlayContext {
            tracks: ids.iter().map(|i| track(i)).collect(),
            start: 0,
            source: QueueSource::Search,
        });
        let first = format!("/{}.", ids[0]);
        self.wait_load(&first);
    }

    fn wait_load(&self, part: &str) {
        self.sink.wait_for(
            "load",
            |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.contains(part)),
        );
    }

    fn wait_playing(&self, id: &str) {
        loop {
            let e = self.ev.recv_timeout(Duration::from_secs(5)).expect("şarkı");
            if matches!(&e, CoreEvent::NowPlaying(n) if n.track.as_ref().is_some_and(|t| t.id == id))
            {
                return;
            }
        }
    }

    /// Ayarların şu anki hâli (önceki olaylar tüketilir).
    fn settings(&self) -> AudioSettings {
        // Önce gönderilen komutların olayları bitsin diye benzersiz bir ayarla işaretlenir.
        std::thread::sleep(Duration::from_millis(50));
        while self.ev.try_recv().is_ok() {}
        self.h.send(AppCommand::RequestAudioSettings);
        loop {
            if let CoreEvent::AudioSettings(s) =
                self.ev.recv_timeout(Duration::from_secs(5)).expect("ayar")
            {
                return s;
            }
        }
    }

    /// `part` içeren yüklemeden hemen önce motorun bildiği hız.
    fn tune_at_load(&self, part: &str) -> f32 {
        let mut last = 1.0;
        for c in self.sink.snapshot() {
            match c {
                PlayerCommand::SetTune { speed, .. } => last = speed,
                PlayerCommand::Load { stream, .. } if stream.url.contains(part) => return last,
                _ => {}
            }
        }
        panic!("yükleme yok: {part}");
    }

    fn start_crossfade(&self) {
        self.player
            .send(PlayerEvent::NearEnd { remaining_ms: 1 })
            .unwrap();
        self.sink.wait_for("preload", |c| {
            matches!(c, PlayerCommand::Preload { id: 1, .. })
        });
        self.player
            .send(PlayerEvent::CrossfadeStarted { id: 1 })
            .unwrap();
        // Konum olayı, motorun önceki geçiş olayının işlendiğini gösterir.
        self.player
            .send(PlayerEvent::Position {
                ms: 90_000,
                duration_ms: Some(100_000),
                seek_gen: 0,
            })
            .unwrap();
        while !matches!(
            self.ev.recv_timeout(Duration::from_secs(5)).unwrap(),
            CoreEvent::Position { ms: 90_000, .. }
        ) {}
    }

    fn next_tunes(&self) -> Vec<(u64, f32)> {
        self.sink
            .snapshot()
            .into_iter()
            .filter_map(|c| match c {
                PlayerCommand::SetNextTune { id, tune } => Some((id, tune.speed)),
                _ => None,
            })
            .collect()
    }
}

#[test]
fn a_remembered_song_keeps_its_speed_and_the_next_one_gets_the_general_values() {
    let r = rig(Store::open_in_memory().unwrap());
    r.play(&["a", "b", "a2"]);
    r.h.send(AppCommand::SetSpeed(0.8));
    r.h.send(AppCommand::SetSongTune(true));
    let s = r.settings();
    assert!(s.song_tune && s.tune == speed(0.8));
    assert_eq!(r.store.song_tune("fake", "a").unwrap(), Some(stored(0.8)));

    // Sonraki şarkı normal hızda; onda yapılan değişiklik geneldir.
    r.h.send(AppCommand::Next);
    r.wait_load("/b.");
    assert_eq!(r.tune_at_load("/b."), 1.0);
    let s = r.settings();
    assert!(!s.song_tune && s.tune == Tune::default());
    r.h.send(AppCommand::SetSpeed(1.25));
    assert_eq!(r.store.song_tune("fake", "b").unwrap(), None);

    // Şarkıya dönünce kendi hızı, ardından gelen şarkıda genel hız.
    r.h.send(AppCommand::PlayTrack(track("a")));
    r.wait_playing("a");
    let s = r.settings();
    assert!(s.song_tune && s.tune == speed(0.8));
    // Hatırlanırken kaydırıcı kaydı günceller, genel hızı değil.
    r.h.send(AppCommand::SetPitch(-2.0));
    assert_eq!(r.settings().tune.pitch_semitones, -2.0);
    let kept = r.store.song_tune("fake", "a").unwrap().unwrap();
    assert_eq!((kept.speed, kept.pitch_semitones), (0.8, -2.0));
    r.h.send(AppCommand::PlayTrack(track("c")));
    r.wait_load("/c.");
    assert_eq!(r.tune_at_load("/c."), 1.25);
    assert_eq!(r.settings().tune, speed(1.25));
}

#[test]
fn forgetting_and_resetting_a_song() {
    let store = Store::open_in_memory().unwrap();
    store.set_song_tune("fake", "a", stored(0.7)).unwrap();
    store.set_song_tune("fake", "b", stored(1.5)).unwrap();
    let r = rig(store);
    r.h.send(AppCommand::SetSpeed(1.1));
    r.play(&["a", "b"]);
    assert_eq!(r.tune_at_load("/a."), 0.7);
    r.h.send(AppCommand::SetSongTune(false));
    let s = r.settings();
    assert!(!s.song_tune && s.tune == speed(1.1), "genel hıza döner");
    assert_eq!(r.store.song_tune("fake", "a").unwrap(), None);
    // "Sıfırla" hem şarkının kaydını hem genel değeri kaldırır.
    r.h.send(AppCommand::Next);
    r.wait_load("/b.");
    assert!(r.settings().song_tune);
    r.h.send(AppCommand::ResetTune);
    let s = r.settings();
    assert!(!s.song_tune && s.tune == Tune::default());
    assert_eq!(r.store.song_tune("fake", "b").unwrap(), None);
}

#[test]
fn only_the_general_speed_survives_a_restart_as_general() {
    let store = Store::open_in_memory().unwrap();
    let r = rig(store.clone());
    r.h.send(AppCommand::SetRememberTune(true));
    r.h.send(AppCommand::SetSpeed(1.2));
    r.play(&["a"]);
    r.h.send(AppCommand::SetSpeed(0.6));
    r.h.send(AppCommand::SetSongTune(true));
    r.settings();
    let again = rig(store);
    assert_eq!(again.settings().tune, speed(1.2));
    again.play(&["a"]);
    assert_eq!(again.tune_at_load("/a."), 0.6);
}

#[test]
fn a_gapless_or_crossfaded_successor_is_given_its_own_speed() {
    let store = Store::open_in_memory().unwrap();
    store.set_song_tune("fake", "b", stored(0.75)).unwrap();
    let r = rig(store);
    r.play(&["a", "b", "c"]);
    r.player
        .send(PlayerEvent::NearEnd { remaining_ms: 1 })
        .unwrap();
    r.sink.wait_for(
        "next tune",
        |c| matches!(c, PlayerCommand::SetNextTune { id: 1, tune } if tune.speed == 0.75),
    );
    // Çalan şarkının kaydırıcısı bekleyen şarkıyı değiştirmez.
    r.h.send(AppCommand::SetSpeed(1.5));
    r.settings();
    assert!(r.next_tunes().iter().all(|t| *t == (1, 0.75)));
    let before = r.sink.snapshot().len();
    r.player.send(PlayerEvent::TakeOver { id: 1 }).unwrap();
    r.player.send(PlayerEvent::TrackEnded).unwrap();
    r.wait_playing("b");
    let s = r.settings();
    assert!(s.song_tune && s.tune == speed(0.75));
    // Devralan şarkı yeniden yüklenmez; motor aynı değeri bir kez daha duyar.
    let after = &r.sink.snapshot()[before..];
    assert!(
        !after
            .iter()
            .any(|c| matches!(c, PlayerCommand::Load { .. }))
    );
    assert!(
        after
            .iter()
            .any(|c| matches!(c, PlayerCommand::SetTune { speed, .. } if *speed == 0.75))
    );

    // Kendi hızı olan şarkıdan sonra gelen, genel hızla (1,5) bekler; genel hız değişirse o da.
    r.player
        .send(PlayerEvent::NearEnd { remaining_ms: 1 })
        .unwrap();
    r.sink.wait_for(
        "next tune c",
        |c| matches!(c, PlayerCommand::SetNextTune { id: 2, tune } if tune.speed == 1.5),
    );
    r.h.send(AppCommand::SetSongTune(false));
    assert_eq!(r.settings().tune, speed(1.5));
    r.h.send(AppCommand::SetSpeed(1.0));
    r.settings();
    assert_eq!(r.next_tunes().last(), Some(&(2, 1.0)));
}

#[test]
fn incoming_tune_is_pinned_before_the_outgoing_song_changes() {
    let store = Store::open_in_memory().unwrap();
    store.set_song_tune("fake", "b", stored(1.25)).unwrap();
    let r = rig(store);
    r.h.send(AppCommand::SetSpeed(1.25));
    r.play(&["a", "b"]);
    r.start_crossfade();
    assert_eq!(r.next_tunes(), [(1, 1.25)]);
    let before = r.sink.snapshot().len();
    r.h.send(AppCommand::SetSpeed(1.5));
    r.settings();
    assert!(matches!(
        &r.sink.snapshot()[before..],
        [PlayerCommand::SetNextTune { id: 1, tune }, PlayerCommand::SetTune { speed: 1.5, .. }, ..]
        if tune.speed == 1.25
    ));
}

#[test]
fn remembering_the_outgoing_song_restores_the_incoming_general_speed() {
    let r = rig(Store::open_in_memory().unwrap());
    r.play(&["a", "b"]);
    r.start_crossfade();
    r.h.send(AppCommand::SetSpeed(0.8));
    r.h.send(AppCommand::SetSongTune(true));
    assert!(r.settings().song_tune);
    assert_eq!(r.next_tunes().last(), Some(&(1, 1.0)));
}

#[test]
fn reloading_settings_retunes_both_sides_of_a_crossfade() {
    let r = rig(Store::open_in_memory().unwrap());
    r.play(&["a", "b"]);
    r.start_crossfade();
    r.store.set_song_tune("fake", "a", stored(2.0)).unwrap();
    r.store.set_song_tune("fake", "b", stored(0.75)).unwrap();
    r.h.send(AppCommand::ReloadAudioSettings);
    assert_eq!(r.settings().tune, speed(2.0));
    assert_eq!(r.next_tunes().last(), Some(&(1, 0.75)));
}

#[test]
fn normal_speed_never_talks_to_the_engine_about_speed() {
    let r = rig(Store::open_in_memory().unwrap());
    r.play(&["a", "b"]);
    r.player
        .send(PlayerEvent::NearEnd { remaining_ms: 1 })
        .unwrap();
    r.sink
        .wait_for("preload", |c| matches!(c, PlayerCommand::Preload { .. }));
    r.settings();
    assert!(!r.sink.snapshot().iter().any(|c| matches!(
        c,
        PlayerCommand::SetTune { .. } | PlayerCommand::SetNextTune { .. }
    )));
}

#[test]
fn listening_together_ignores_the_songs_own_speed() {
    let store = Store::open_in_memory().unwrap();
    store.set_song_tune("fake", "a", stored(0.7)).unwrap();
    let r = rig(store);
    r.h.send(AppCommand::SetSpeed(1.25));
    r.h.send(AppCommand::PlayTrackAt {
        track: track("a"),
        ms: 0,
        playing: true,
    });
    r.wait_load("/a.");
    assert_eq!(r.tune_at_load("/a."), 1.0);
    assert!(!r.settings().song_tune);
    r.h.send(AppCommand::SetSongTune(true));
    r.h.send(AppCommand::SetSpeed(1.5));
    r.h.send(AppCommand::ReloadAudioSettings);
    assert_eq!(r.settings().tune, Tune::default());
    assert_eq!(r.store.song_tune("fake", "a").unwrap(), Some(stored(0.7)));
    r.h.send(AppCommand::EndSharedPlayback);
    assert_eq!(r.settings().tune, speed(0.7));
    r.h.send(AppCommand::SetSongTune(false));
    assert_eq!(r.settings().tune, speed(1.25));
}

#[test]
fn the_host_uses_normal_speed_across_track_changes_without_saving_it() {
    let store = Store::open_in_memory().unwrap();
    store.set_song_tune("fake", "a", stored(0.7)).unwrap();
    store.set_song_tune("fake", "b", stored(1.5)).unwrap();
    let r = rig(store);
    r.h.send(AppCommand::SetRememberTune(true));
    r.h.send(AppCommand::SetSpeed(1.25));
    r.play(&["a", "b"]);
    r.start_crossfade();
    r.h.send(AppCommand::SetHosting(true));
    for cmd in [
        AppCommand::SetSpeed(0.5),
        AppCommand::SetPitch(2.0),
        AppCommand::SetPreservePitch(false),
        AppCommand::ApplyTunePreset(flowy_core::TunePreset::Slowed),
        AppCommand::SetSongTune(true),
        AppCommand::SetRememberTune(false),
        AppCommand::ResetTune,
    ] {
        r.h.send(cmd);
    }
    let settings = r.settings();
    assert_eq!(settings.tune, Tune::default());
    assert!(settings.remember_tune && !settings.song_tune && settings.effect.is_off());
    assert_eq!(r.next_tunes().last(), Some(&(1, 1.0)));
    assert_eq!(r.store.song_tune("fake", "a").unwrap(), Some(stored(0.7)));
    r.h.send(AppCommand::PlayTrack(track("b")));
    r.wait_load("/b.");
    assert_eq!(r.tune_at_load("/b."), 1.0);
    r.h.send(AppCommand::SetHosting(false));
    assert_eq!(r.settings().tune, speed(1.5));
    assert_eq!(rig(r.store.clone()).settings().tune, speed(1.25));
}

#[test]
fn preview_uses_the_general_speed_and_cannot_replace_a_saved_song_tune() {
    let store = Store::open_in_memory().unwrap();
    store.set_song_tune("fake", "b", stored(0.7)).unwrap();
    let r = rig(store);
    r.h.send(AppCommand::SetSpeed(1.25));
    r.play(&["a"]);
    r.h.send(AppCommand::Preview(track("b")));
    r.wait_load("/b.");
    r.h.send(AppCommand::SetSongTune(true));
    let settings = r.settings();
    assert_eq!(settings.tune, speed(1.25));
    assert!(!settings.song_tune);
    assert_eq!(r.store.song_tune("fake", "b").unwrap(), Some(stored(0.7)));
}
