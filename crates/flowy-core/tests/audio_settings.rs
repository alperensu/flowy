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
    assert_eq!(eq_commands(&sink).last().unwrap().gains_db, bas.gains_db);
    assert!(matches!(
        sink.snapshot().last(),
        Some(PlayerCommand::SetSkipSilence(false))
    ));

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
    assert!(eq_commands(&sink).last().unwrap().is_flat());
}
