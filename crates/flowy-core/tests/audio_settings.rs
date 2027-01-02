mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use flowy_audio::{EqParams, EqSettings, PlayerCommand};
use flowy_core::{
    AppCommand, AudioSettings, CUSTOM_PRESET_ID, Controller, ControllerHandle, CoreEvent,
    EQ_PRESETS, SLEEP_FADE_DEFAULT_SECS,
};
use flowy_store::{Store, keys};

fn spawn(
    store: &Store,
) -> (
    ControllerHandle,
    crossbeam_channel::Receiver<CoreEvent>,
    Arc<RecordingSink>,
) {
    let sink = Arc::new(RecordingSink::default());
    let (_tx, player_rx) = crossbeam_channel::unbounded();
    let (h, ev) = Controller::new_with_sink(
        Arc::new(FakeMeta),
        FakeAudio::new(),
        Arc::new(FakeLyrics),
        sink.clone(),
        player_rx,
        store.clone(),
    );
    (h, ev, sink)
}

fn next_settings(ev: &crossbeam_channel::Receiver<CoreEvent>) -> AudioSettings {
    loop {
        match ev
            .recv_timeout(Duration::from_secs(5))
            .expect("audio settings event")
        {
            CoreEvent::AudioSettings(s) => return s,
            _ => continue,
        }
    }
}

/// Waits until the (debounced) equalizer record satisfies `pred`.
fn wait_saved(store: &Store, pred: impl Fn(&EqSettings) -> bool) -> EqSettings {
    let end = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(e) = store.get::<EqSettings>(keys::AUDIO_EQ)
            && pred(&e)
        {
            return e;
        }
        assert!(std::time::Instant::now() < end, "equalizer not saved");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Waits for the engine commands: a reload reports its settings before the last of them.
fn wait_commands(sink: &RecordingSink, pred: impl Fn(&[PlayerCommand]) -> bool) {
    let end = std::time::Instant::now() + Duration::from_secs(5);
    while !pred(&sink.snapshot()) {
        assert!(std::time::Instant::now() < end, "engine commands not sent");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn eq_commands(sink: &RecordingSink) -> Vec<EqParams> {
    sink.snapshot()
        .iter()
        .filter_map(|c| match c {
            PlayerCommand::SetEqualizer(p) => Some(*p),
            _ => None,
        })
        .collect()
}

#[test]
fn defaults_send_nothing_and_report_a_disabled_flat_eq() {
    let store = Store::open_in_memory().unwrap();
    let (h, ev, sink) = spawn(&store);
    h.send(AppCommand::RequestAudioSettings);
    let s = next_settings(&ev);
    assert_eq!(s.eq, EqSettings::default());
    assert!(!s.eq.enabled);
    assert!(!s.skip_silence);
    assert_eq!(s.sleep_fade_secs, SLEEP_FADE_DEFAULT_SECS);
    assert!(sink.snapshot().is_empty());
}

#[test]
fn presets_load_apply_and_persist() {
    let store = Store::open_in_memory().unwrap();
    let (h, ev, sink) = spawn(&store);
    h.send(AppCommand::SetEqPreset("rock".into()));
    let s = next_settings(&ev);
    let rock = EQ_PRESETS.iter().find(|p| p.id == "rock").unwrap();
    assert!(s.eq.enabled);
    assert_eq!(s.eq.preset, "rock");
    assert_eq!(s.eq.preset_name(), "Rock");
    assert_eq!(s.eq.gains_db, rock.gains_db);
    assert_eq!(eq_commands(&sink).last().unwrap().gains_db, rock.gains_db);
    let want = s.eq.clone();
    wait_saved(&store, |e| *e == want);

    // Unknown ids are ignored.
    h.send(AppCommand::SetEqPreset("yok".into()));
    h.send(AppCommand::SetEqEnabled(false));
    let s = next_settings(&ev);
    assert_eq!(s.eq.preset, "rock");
    assert!(!s.eq.enabled);
    // Disabled: the engine gets a flat curve, the stored curve is kept.
    assert!(eq_commands(&sink).last().unwrap().is_flat());
    assert_eq!(s.eq.gains_db, rock.gains_db);
}

#[test]
fn band_edits_become_the_custom_curve_and_survive_preset_switches() {
    let store = Store::open_in_memory().unwrap();
    let (h, ev, _sink) = spawn(&store);
    h.send(AppCommand::SetEqPreset("bas".into()));
    next_settings(&ev);
    h.send(AppCommand::SetEqBand {
        band: 9,
        gain_db: 20.0, // clamped
    });
    let s = next_settings(&ev);
    assert_eq!(s.eq.preset, CUSTOM_PRESET_ID);
    assert_eq!(s.eq.preset_name(), "Özel");
    assert_eq!(s.eq.gains_db[0], 6.0); // started from the bass preset
    assert_eq!(s.eq.gains_db[9], 12.0);
    h.send(AppCommand::SetEqPreamp(-5.0));
    let custom = next_settings(&ev).eq;
    assert_eq!(custom.preamp_db, -5.0);

    h.send(AppCommand::SetEqPreset("pop".into()));
    assert_eq!(next_settings(&ev).eq.preset, "pop");
    h.send(AppCommand::SetEqPreset(CUSTOM_PRESET_ID.into()));
    let back = next_settings(&ev).eq;
    assert_eq!(back, custom);
    let saved = wait_saved(&store, |e| e.preset == CUSTOM_PRESET_ID);
    assert_eq!(saved.custom, custom.curve());
    assert_eq!(saved, custom);
    // Out-of-range band index: ignored.
    h.send(AppCommand::SetEqBand {
        band: 10,
        gain_db: 3.0,
    });
    h.send(AppCommand::RequestAudioSettings);
    assert_eq!(next_settings(&ev).eq, custom);
}

#[test]
fn reset_returns_to_the_default_off_and_flat_and_clears_the_custom_curve() {
    let store = Store::open_in_memory().unwrap();
    let (h, ev, sink) = spawn(&store);
    h.send(AppCommand::SetEqBand {
        band: 3,
        gain_db: 5.0,
    });
    next_settings(&ev);
    h.send(AppCommand::SetEqPreset("rock".into()));
    h.send(AppCommand::SetEqEnabled(false));
    next_settings(&ev);
    let s = next_settings(&ev);
    assert!(!s.eq.enabled);
    assert_ne!(s.eq.custom, EqParams::FLAT);

    h.send(AppCommand::ResetEq);
    let s = next_settings(&ev);
    assert_eq!(s.eq, EqSettings::default());
    assert!(!s.eq.enabled);
    assert!(eq_commands(&sink).last().unwrap().is_flat());
    // Seçilen "Özel" artık eski eğriyi geri getirmez.
    h.send(AppCommand::SetEqPreset(CUSTOM_PRESET_ID.into()));
    assert!(next_settings(&ev).eq.curve().is_flat());
    let want = EqSettings::custom(EqParams::FLAT);
    wait_saved(&store, |e| *e == want);
}

#[test]
fn saved_settings_are_restored_on_startup() {
    let store = Store::open_in_memory().unwrap();
    {
        let (h, ev, _sink) = spawn(&store);
        h.send(AppCommand::SetEqBand {
            band: 2,
            gain_db: 4.5,
        });
        next_settings(&ev);
        h.send(AppCommand::SetSkipSilence(true));
        next_settings(&ev);
        h.send(AppCommand::SetSleepFadeSecs(15));
        next_settings(&ev);
        h.send(AppCommand::Shutdown);
        // Shutdown saves the pending (debounced) equalizer change before the loop ends.
        while ev.recv_timeout(Duration::from_secs(5)).is_ok() {}
    }
    let (h, ev, sink) = spawn(&store);
    h.send(AppCommand::RequestAudioSettings);
    let s = next_settings(&ev);
    assert!(s.eq.enabled);
    assert_eq!(s.eq.preset, CUSTOM_PRESET_ID);
    assert_eq!(s.eq.gains_db[2], 4.5);
    assert!(s.skip_silence);
    assert_eq!(s.sleep_fade_secs, 15);
    let cmds = sink.snapshot();
    assert!(
        cmds.iter()
            .any(|c| matches!(c, PlayerCommand::SetEqualizer(p) if p.gains_db[2] == 4.5))
    );
    assert!(
        cmds.iter()
            .any(|c| matches!(c, PlayerCommand::SetSkipSilence(true)))
    );
}

#[test]
fn corrupt_stored_values_are_sanitized() {
    let store = Store::open_in_memory().unwrap();
    store
        .set(
            keys::AUDIO_EQ,
            &serde_json::json!({
                "enabled": true,
                "preset": "bilinmeyen",
                "preamp_db": 99.0,
                "gains_db": [50.0, -50.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]
            }),
        )
        .unwrap();
    store.set(keys::SLEEP_FADE_SECS, &0u32).unwrap();
    let (h, ev, sink) = spawn(&store);
    h.send(AppCommand::RequestAudioSettings);
    let s = next_settings(&ev);
    assert_eq!(s.eq.preset, CUSTOM_PRESET_ID);
    assert_eq!(s.eq.preamp_db, 6.0);
    assert_eq!(&s.eq.gains_db[..2], &[12.0, -12.0]);
    assert_eq!(s.sleep_fade_secs, 10);
    let p = eq_commands(&sink)[0];
    assert_eq!(p.gains_db[0], 12.0);
}

#[test]
fn skip_silence_reaches_the_engine() {
    let store = Store::open_in_memory().unwrap();
    let (h, ev, sink) = spawn(&store);
    h.send(AppCommand::SetSkipSilence(true));
    assert!(next_settings(&ev).skip_silence);
    h.send(AppCommand::SetSkipSilence(false));
    assert!(!next_settings(&ev).skip_silence);
    let cmds: Vec<bool> = sink
        .snapshot()
        .iter()
        .filter_map(|c| match c {
            PlayerCommand::SetSkipSilence(on) => Some(*on),
            _ => None,
        })
        .collect();
    assert_eq!(cmds, [true, false]);
    assert_eq!(store.get::<bool>(keys::AUDIO_SKIP_SILENCE), Some(false));
}

#[test]
fn reload_applies_replaced_stored_settings_and_clears_removed_ones() {
    let store = Store::open_in_memory().unwrap();
    let (h, ev, sink) = spawn(&store);
    h.send(AppCommand::SetEqPreset("rock".into()));
    h.send(AppCommand::SetSkipSilence(true));
    next_settings(&ev);
    next_settings(&ev);
    wait_saved(&store, |e| e.preset == "rock");

    // An import replaced the stored record: another preset, silence skipping gone.
    let bas = EqSettings::from_preset("bas").unwrap();
    store.set(keys::AUDIO_EQ, &bas).unwrap();
    store.remove_settings(&[keys::AUDIO_SKIP_SILENCE]).unwrap();
    h.send(AppCommand::ReloadAudioSettings);
    let s = loop {
        let s = next_settings(&ev);
        if s.eq.preset == "bas" {
            break s;
        }
    };
    assert!(!s.skip_silence);
    wait_commands(&sink, |c| {
        matches!(c.last(), Some(PlayerCommand::SetSkipSilence(false)))
    });
    assert_eq!(eq_commands(&sink).last().unwrap().gains_db, bas.gains_db);

    // Everything removed: back to a flat, disabled curve.
    store.remove_settings(&[keys::AUDIO_EQ]).unwrap();
    h.send(AppCommand::ReloadAudioSettings);
    let s = loop {
        let s = next_settings(&ev);
        if !s.eq.enabled {
            break s;
        }
    };
    assert_eq!(s.eq, EqSettings::default());
    wait_commands(&sink, |_| {
        eq_commands(&sink).last().is_some_and(|p| p.is_flat())
    });
}

// ---- speed / pitch, loop, per-device EQ, saved presets, crossfeed, smart transitions ----

use flowy_audio::{CrossfeedLevel, Tune};

fn tune_commands(sink: &RecordingSink) -> Vec<(f32, f32, bool)> {
    sink.snapshot()
        .iter()
        .filter_map(|c| match c {
            PlayerCommand::SetTune {
                speed,
                pitch_semitones,
                preserve_pitch,
            } => Some((*speed, *pitch_semitones, *preserve_pitch)),
            _ => None,
        })
        .collect()
}

#[test]
fn new_audio_settings_default_to_off_and_send_nothing() {
    let store = Store::open_in_memory().unwrap();
    let (h, ev, sink) = spawn(&store);
    h.send(AppCommand::RequestAudioSettings);
    let s = next_settings(&ev);
    assert!(!s.eq_per_device && !s.remember_tune);
    assert!(s.eq_user_presets.is_empty());
    assert_eq!(s.crossfeed, CrossfeedLevel::Off);
    assert!(!s.smart_transitions, "smart transitions are off by default");
    assert_eq!(s.tune, Tune::default());
    assert!(s.tune.preserve_pitch, "tone is preserved by default");
    assert_eq!((s.loop_a_ms, s.loop_b_ms), (None, None));
    assert!(sink.snapshot().is_empty());
}

#[test]
fn speed_and_pitch_are_snapped_sent_and_forgotten_unless_remembered() {
    let store = Store::open_in_memory().unwrap();
    let (h, ev, sink) = spawn(&store);
    h.send(AppCommand::SetSpeed(1.234));
    let s = next_settings(&ev);
    assert_eq!(s.tune.speed, 1.25);
    h.send(AppCommand::SetPitch(9.0));
    assert_eq!(next_settings(&ev).tune.pitch_semitones, 6.0);
    h.send(AppCommand::SetPreservePitch(false));
    assert!(!next_settings(&ev).tune.preserve_pitch);
    assert_eq!(tune_commands(&sink).last(), Some(&(1.25, 6.0, false)));
    // Per session: nothing was stored, so a restart starts from the defaults.
    assert!(store.get::<Tune>(keys::AUDIO_TUNE).is_none());
    let (h2, ev2, sink2) = spawn(&store);
    h2.send(AppCommand::RequestAudioSettings);
    assert_eq!(next_settings(&ev2).tune, Tune::default());
    assert!(tune_commands(&sink2).is_empty());

    // "Hızı hatırla": the next restart brings the speed back and tells the engine.
    h.send(AppCommand::SetRememberTune(true));
    next_settings(&ev);
    h.send(AppCommand::SetSpeed(0.75));
    next_settings(&ev);
    let (h3, ev3, sink3) = spawn(&store);
    h3.send(AppCommand::RequestAudioSettings);
    let s = next_settings(&ev3);
    assert!(s.remember_tune);
    assert_eq!(s.tune.speed, 0.75);
    assert_eq!(tune_commands(&sink3).last().map(|t| t.0), Some(0.75));

    h3.send(AppCommand::ResetTune);
    assert_eq!(next_settings(&ev3).tune, Tune::default());
    // Turning remembering off forgets the stored value.
    h3.send(AppCommand::SetRememberTune(false));
    next_settings(&ev3);
    assert!(store.get::<Tune>(keys::AUDIO_TUNE).is_none());
}

#[test]
fn effects_shortcuts_and_reset_reach_the_engine_and_persist_only_when_remembered() {
    use flowy_audio::{Effect, EffectKind};
    use flowy_core::TunePreset;
    let effects = |sink: &RecordingSink| -> Vec<Effect> {
        sink.snapshot()
            .iter()
            .filter_map(|c| match c {
                PlayerCommand::SetEffect(e) => Some(*e),
                _ => None,
            })
            .collect()
    };
    let store = Store::open_in_memory().unwrap();
    let (h, ev, sink) = spawn(&store);
    h.send(AppCommand::SetEffect(EffectKind::Echo));
    assert_eq!(next_settings(&ev).effect.kind, EffectKind::Echo);
    h.send(AppCommand::SetEffectAmount(0.31));
    assert_eq!(next_settings(&ev).effect.amount, 0.3);
    assert_eq!(effects(&sink).last().unwrap().amount, 0.3);
    assert!(store.get::<Effect>(keys::AUDIO_EFFECT).is_none());

    h.send(AppCommand::ApplyTunePreset(TunePreset::Slowed));
    let s = next_settings(&ev);
    assert_eq!((s.tune, s.effect), TunePreset::Slowed.values());
    assert!(s.tune.speed < 1.0 && !s.tune.preserve_pitch);
    h.send(AppCommand::SetRememberTune(true));
    next_settings(&ev);
    let (h2, ev2, sink2) = spawn(&store);
    h2.send(AppCommand::RequestAudioSettings);
    assert_eq!(next_settings(&ev2).effect.kind, EffectKind::Reverb);
    assert_eq!(effects(&sink2).len(), 1);

    // "Hızlı" has no effect of its own: the reverb goes.
    h.send(AppCommand::ApplyTunePreset(TunePreset::Fast));
    let s = next_settings(&ev);
    assert!(s.effect.is_off() && s.tune.speed > 1.0);
    h.send(AppCommand::SetEffect(EffectKind::Chorus));
    next_settings(&ev);
    h.send(AppCommand::ResetTune);
    let s = next_settings(&ev);
    assert!(s.effect.is_off() && s.tune.is_identity());
    assert!(effects(&sink).last().unwrap().is_off());
    h.send(AppCommand::SetRememberTune(false));
    next_settings(&ev);
    assert!(store.get::<Effect>(keys::AUDIO_EFFECT).is_none());
}

#[test]
fn loop_points_need_a_playing_track() {
    let store = Store::open_in_memory().unwrap();
    let (h, ev, sink) = spawn(&store);
    h.send(AppCommand::SetLoopA);
    h.send(AppCommand::SetLoopB);
    h.send(AppCommand::ClearLoop);
    let s = next_settings(&ev);
    // Only ClearLoop answers; nothing was armed without a track.
    assert_eq!((s.loop_a_ms, s.loop_b_ms), (None, None));
    assert!(matches!(
        sink.snapshot().last(),
        Some(PlayerCommand::SetLoop(None))
    ));
}

#[test]
fn crossfeed_and_smart_transitions_reach_the_engine_and_persist() {
    let store = Store::open_in_memory().unwrap();
    let (h, ev, sink) = spawn(&store);
    h.send(AppCommand::SetCrossfeed(CrossfeedLevel::Medium));
    assert_eq!(next_settings(&ev).crossfeed, CrossfeedLevel::Medium);
    h.send(AppCommand::SetSmartTransitions(true));
    assert!(next_settings(&ev).smart_transitions);
    let cmds = sink.snapshot();
    assert!(
        cmds.iter()
            .any(|c| matches!(c, PlayerCommand::SetCrossfeed(CrossfeedLevel::Medium)))
    );
    assert!(
        cmds.iter()
            .any(|c| matches!(c, PlayerCommand::SetSmartTransitions(true)))
    );
    assert_eq!(store.get::<i64>(keys::AUDIO_CROSSFEED), Some(2));
    assert_eq!(store.get::<bool>(keys::AUDIO_SMART_TRANSITIONS), Some(true));
    // A restart restores them and tells the engine (only the non-defaults).
    let (h2, ev2, sink2) = spawn(&store);
    h2.send(AppCommand::RequestAudioSettings);
    let s = next_settings(&ev2);
    assert_eq!(s.crossfeed, CrossfeedLevel::Medium);
    assert!(s.smart_transitions);
    let cmds = sink2.snapshot();
    assert!(
        cmds.iter()
            .any(|c| matches!(c, PlayerCommand::SetCrossfeed(CrossfeedLevel::Medium)))
    );
    assert!(
        cmds.iter()
            .any(|c| matches!(c, PlayerCommand::SetSmartTransitions(true)))
    );
}

#[test]
fn the_equalizer_curve_follows_the_output_device_when_enabled() {
    let store = Store::open_in_memory().unwrap();
    let (h, ev, sink) = spawn(&store);
    // Off by default: a device change keeps the one curve.
    h.send(AppCommand::SetEqPreset("bas".into()));
    next_settings(&ev);
    h.send(AppCommand::SetOutputDevice(Some("bt".into())));
    assert_eq!(next_settings(&ev).eq.preset, "bas");

    h.send(AppCommand::SetOutputDevice(None));
    assert_eq!(next_settings(&ev).eq.preset, "bas");
    h.send(AppCommand::SetEqPerDevice(true));
    assert!(next_settings(&ev).eq_per_device);
    // The live curve (bas) belongs to the default output. A new device starts flat…
    h.send(AppCommand::SetOutputDevice(Some("bt".into())));
    let s = next_settings(&ev);
    assert_eq!(s.eq, EqSettings::default());
    assert!(eq_commands(&sink).last().unwrap().is_flat());
    // …gets its own curve…
    h.send(AppCommand::SetEqPreset("rock".into()));
    assert_eq!(next_settings(&ev).eq.preset, "rock");
    // …and each device gets its curve back when it returns.
    h.send(AppCommand::SetOutputDevice(None));
    assert_eq!(next_settings(&ev).eq.preset, "bas");
    h.send(AppCommand::SetOutputDevice(Some("bt".into())));
    assert_eq!(next_settings(&ev).eq.preset, "rock");
    // The engine was told about every device change.
    let devices: Vec<Option<String>> = sink
        .snapshot()
        .iter()
        .filter_map(|c| match c {
            PlayerCommand::SetOutputDevice(d) => Some(d.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(devices.last(), Some(&Some("bt".to_string())));

    // Saved: a restart on the same device keeps its curve; the other device keeps its own.
    wait_saved(&store, |e| e.preset == "rock");
    let (h2, ev2, _sink2) = spawn(&store);
    h2.send(AppCommand::SetOutputDevice(Some("bt".into())));
    let s = next_settings(&ev2);
    assert_eq!(s.eq.preset, "rock");
    assert!(s.eq_per_device);
    h2.send(AppCommand::SetOutputDevice(None));
    assert_eq!(next_settings(&ev2).eq.preset, "bas");
}

#[test]
fn saved_presets_can_be_saved_selected_renamed_deleted_and_survive_restarts() {
    let store = Store::open_in_memory().unwrap();
    let (h, ev, sink) = spawn(&store);
    h.send(AppCommand::SetEqBand {
        band: 0,
        gain_db: 5.0,
    });
    next_settings(&ev);
    h.send(AppCommand::SaveEqPreset("  Akşam  ".into()));
    let s = next_settings(&ev);
    assert_eq!(s.eq_user_presets.len(), 1);
    let id = s.eq_user_presets[0].id.clone();
    assert_eq!(s.eq_user_presets[0].name, "Akşam");
    assert_eq!(
        s.eq.preset,
        format!("user:{id}"),
        "the saved preset is selected"
    );
    assert_eq!(s.eq.gains_db[0], 5.0);

    // Name rules: built-in names are refused, nothing changes.
    h.send(AppCommand::SaveEqPreset("Rock".into()));
    assert_eq!(next_settings(&ev).eq_user_presets.len(), 1);

    // Another preset, then back to the saved one by its id.
    h.send(AppCommand::SetEqPreset("pop".into()));
    next_settings(&ev);
    h.send(AppCommand::SetEqPreset(format!("user:{id}")));
    let s = next_settings(&ev);
    assert_eq!(s.eq.gains_db[0], 5.0);
    assert!(s.eq.enabled);
    assert_eq!(eq_commands(&sink).last().unwrap().gains_db[0], 5.0);

    h.send(AppCommand::RenameEqPreset {
        id: id.clone(),
        name: "Gece".into(),
    });
    assert_eq!(next_settings(&ev).eq_user_presets[0].name, "Gece");

    // A restart brings the list back, and the selection stays a valid saved one.
    wait_saved(&store, |e| e.preset == format!("user:{id}"));
    let (h2, ev2, _s2) = spawn(&store);
    h2.send(AppCommand::RequestAudioSettings);
    let s = next_settings(&ev2);
    assert_eq!(s.eq_user_presets[0].name, "Gece");
    assert_eq!(s.eq.preset, format!("user:{id}"));

    // Deleting the selected one keeps the curve as "Özel".
    h2.send(AppCommand::DeleteEqPreset(id));
    let s = next_settings(&ev2);
    assert!(s.eq_user_presets.is_empty());
    assert_eq!(s.eq.preset, CUSTOM_PRESET_ID);
    assert_eq!(s.eq.gains_db[0], 5.0);
}

#[test]
fn at_most_thirty_saved_presets() {
    let store = Store::open_in_memory().unwrap();
    let (h, ev, _sink) = spawn(&store);
    for i in 0..32 {
        h.send(AppCommand::SaveEqPreset(format!("Ayar {i}")));
    }
    let mut last = None;
    while let Ok(CoreEvent::AudioSettings(s)) = ev.recv_timeout(Duration::from_millis(500)) {
        last = Some(s);
    }
    assert_eq!(last.unwrap().eq_user_presets.len(), 30);
}

#[test]
fn an_imported_per_device_switch_keeps_the_live_curve_on_the_first_device_change() {
    let store = Store::open_in_memory().unwrap();
    store
        .set(keys::AUDIO_EQ, &EqSettings::from_preset("rock").unwrap())
        .unwrap();
    store.set(keys::AUDIO_EQ_PER_DEVICE, &true).unwrap();
    // No `audio.eq_devices` (it is never exported): the curve belongs to the current device.
    let (h, ev, _sink) = spawn(&store);
    h.send(AppCommand::SetOutputDevice(Some("bt".into())));
    h.send(AppCommand::SetOutputDevice(None));
    let s = loop {
        let s = next_settings(&ev);
        if s.eq.preset == "rock" {
            break s;
        }
    };
    assert!(
        s.eq.enabled,
        "the original curve came back on the default output"
    );
}

#[test]
fn deleting_a_saved_preset_clears_it_from_stored_device_curves() {
    let store = Store::open_in_memory().unwrap();
    let (h, ev, _sink) = spawn(&store);
    h.send(AppCommand::SetEqPerDevice(true));
    next_settings(&ev);
    h.send(AppCommand::SaveEqPreset("Gece".into()));
    let id = next_settings(&ev).eq_user_presets[0].id.clone();
    h.send(AppCommand::SetOutputDevice(Some("bt".into())));
    next_settings(&ev);
    h.send(AppCommand::DeleteEqPreset(id.clone()));
    next_settings(&ev);
    // Back on the first device: its curve no longer points at the removed preset.
    h.send(AppCommand::SetOutputDevice(None));
    let s = next_settings(&ev);
    assert!(!s.eq.preset.starts_with("user:"), "{}", s.eq.preset);
}

const HEADPHONE_TXT: &str = "Preamp: -3 dB\nFilter 1: ON PK Fc 100 Hz Gain 2 dB Q 1";

#[test]
fn headphone_profiles_follow_the_output_independently_of_the_ten_band_curve() {
    let store = Store::open_in_memory().unwrap();
    let (h, ev, sink) = spawn(&store);
    h.send(AppCommand::SetEqPreset("rock".into()));
    let initial = next_settings(&ev);
    h.send(AppCommand::ImportHeadphoneEq {
        device: initial.headphone_device,
        text: HEADPHONE_TXT.into(),
    });
    let selected = next_settings(&ev);
    assert!(selected.headphone.enabled);
    assert_eq!(selected.eq, initial.eq);
    assert!(!selected.eq_per_device);
    h.send(AppCommand::SetOutputDevice(Some("bt".into())));
    let other = next_settings(&ev);
    assert!(other.headphone.profile.is_none());
    assert_eq!(other.eq, initial.eq);
    assert!(matches!(
        sink.snapshot().last(),
        Some(PlayerCommand::SetHeadphoneEq(None))
    ));
    h.send(AppCommand::SetOutputDevice(None));
    assert_eq!(next_settings(&ev).headphone, selected.headphone);
    assert!(matches!(
        sink.snapshot().last(),
        Some(PlayerCommand::SetHeadphoneEq(Some(_)))
    ));
    h.send(AppCommand::SetHeadphoneEqEnabled(false));
    let off = next_settings(&ev);
    assert!(!off.headphone.enabled);
    assert_eq!(off.headphone.profile, selected.headphone.profile);
    assert!(matches!(
        sink.snapshot().last(),
        Some(PlayerCommand::SetHeadphoneEq(None))
    ));
    h.send(AppCommand::SetHeadphoneEqEnabled(true));
    assert!(next_settings(&ev).headphone.enabled);
    h.send(AppCommand::RemoveHeadphoneProfile);
    assert!(next_settings(&ev).headphone.profile.is_none());
    assert!(matches!(
        sink.snapshot().last(),
        Some(PlayerCommand::SetHeadphoneEq(None))
    ));
    let book = store
        .get::<flowy_audio::DeviceEqs>(keys::AUDIO_EQ_DEVICES)
        .unwrap();
    assert!(book.headphones.is_empty());
}

#[test]
fn headphone_profile_starts_offline_on_the_saved_output() {
    let store = Store::open_in_memory().unwrap();
    let (h, ev, _) = spawn(&store);
    let device = "bt".to_string();
    h.send(AppCommand::SetOutputDevice(Some(device.clone())));
    next_settings(&ev);
    h.send(AppCommand::SelectHeadphoneProfile(
        flowy_audio::HeadphoneProfile {
            product: "WH-1000XM5".into(),
            vendor: "Sony".into(),
            details: "ANC".into(),
            params: flowy_audio::parse_parametric_eq_txt(HEADPHONE_TXT).unwrap(),
            ..Default::default()
        },
    ));
    let selected = next_settings(&ev);
    store.set(keys::AUDIO_OUTPUT_DEVICE, &device).unwrap();
    let (restart, ev, sink) = spawn(&store);
    restart.send(AppCommand::RequestAudioSettings);
    assert_eq!(next_settings(&ev).headphone, selected.headphone);
    assert!(
        sink.snapshot()
            .iter()
            .any(|c| matches!(c, PlayerCommand::SetHeadphoneEq(Some(_))))
    );
}

#[test]
fn bad_or_late_headphone_import_keeps_the_previous_profile() {
    let store = Store::open_in_memory().unwrap();
    let (h, ev, sink) = spawn(&store);
    let device = flowy_core::device_key(None);
    h.send(AppCommand::ImportHeadphoneEq {
        device: device.clone(),
        text: HEADPHONE_TXT.into(),
    });
    let selected = next_settings(&ev);
    let before = sink.snapshot().len();
    for (device, text) in [(device, "invalid"), ("bt".into(), HEADPHONE_TXT)] {
        h.send(AppCommand::ImportHeadphoneEq {
            device,
            text: text.into(),
        });
        assert!(matches!(
            ev.recv_timeout(Duration::from_secs(5)),
            Ok(CoreEvent::Toast(_))
        ));
    }
    h.send(AppCommand::RequestAudioSettings);
    assert_eq!(next_settings(&ev).headphone, selected.headphone);
    assert_eq!(sink.snapshot().len(), before);
}
