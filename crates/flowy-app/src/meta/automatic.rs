//! Çekirdekle aynı ömür. Android'de etkinlik yeniden yaratıldığında ikinci tur kurulmaz.
use std::time::Duration;

use flowy_core::{Conditions, ControllerHandle, ListEngine, LocalNow, RoundOutcome};
use flowy_store::Store;
use tokio::sync::watch;

use super::Meta;

const FIRST: Duration = Duration::from_secs(180);
const RETRY: Duration = Duration::from_secs(30 * 60);

#[derive(Clone)]
pub struct Automatic {
    pub engine: ListEngine,
    active: watch::Sender<bool>,
}

impl Automatic {
    pub fn set_active(&self, on: bool) {
        self.active.send_if_modified(|active| {
            let changed = *active != on;
            *active = on;
            changed
        });
    }
}

impl Meta {
    pub fn start_lists(&mut self, store: &Store, handle: ControllerHandle) {
        let engine = ListEngine::new(store, self.yt.clone());
        let enabled = store.get(flowy_core::LISTS_ENABLED_KEY).unwrap_or(true);
        let (active, changes) = watch::channel(enabled);
        self.spawn(schedule(engine.clone(), handle, changes));
        self.lists = Some(Automatic { engine, active });
    }
}

pub fn conditions(handle: &ControllerHandle) -> Conditions {
    Conditions {
        online: !handle.known_offline(),
        metered: flowy_core::network::metered(),
        game_mode: crate::game::engaged(),
    }
}

fn next(now: LocalNow, retry: bool) -> Duration {
    let local = now.unix_ms + i64::from(now.utc_offset_min) * 60_000;
    let time = local.rem_euclid(86_400_000);
    let until = [5, 12, 17, 22, 24]
        .into_iter()
        .map(|hour| hour * 3_600_000 - time)
        .find(|&ms| ms > 0)
        .unwrap_or(86_400_000);
    let period = Duration::from_millis(until as u64);
    if retry { period.min(RETRY) } else { period }
}

async fn schedule(
    engine: ListEngine,
    handle: ControllerHandle,
    mut changes: watch::Receiver<bool>,
) {
    let mut delay = FIRST;
    loop {
        if !*changes.borrow_and_update() {
            if changes.changed().await.is_err() {
                return;
            }
            delay = FIRST;
            continue;
        }
        let round = async {
            tokio::time::sleep(delay).await;
            let handle = handle.clone();
            engine
                .run_background_with(move || conditions(&handle))
                .await
        };
        tokio::select! {
            biased;
            changed = changes.changed() => {
                if changed.is_err() { return; }
                delay = FIRST;
            }
            result = round => {
                let retry = match &result {
                    Ok(RoundOutcome::Disabled) => false,
                    Ok(RoundOutcome::Postponed(_)) => true,
                    Ok(_) => false,
                    Err(e) => {
                        crate::warn(format!("otomatik listeler yenilenemedi: {e:#}"));
                        true
                    }
                };
                if !matches!(result, Ok(RoundOutcome::Disabled)) {
                    crate::pages::controller::post_pages(|p| p.automatic_changed());
                }
                delay = next(LocalNow {
                    unix_ms: flowy_store::unix_now_ms(),
                    utc_offset_min: flowy_store::local_utc_offset_min(),
                }, retry);
            }
        }
    }
}

#[test]
fn next_wake_follows_local_periods_and_only_retries_a_postponed_round() {
    let at = |hour: i64, minute: i64| LocalNow {
        unix_ms: (hour * 60 + minute - 180) * 60_000,
        utc_offset_min: 180,
    };
    assert_eq!(next(at(23, 59), false), Duration::from_secs(60));
    assert_eq!(next(at(0, 0), false), Duration::from_secs(5 * 3600));
    assert_eq!(next(at(5, 0), false), Duration::from_secs(7 * 3600));
    assert_eq!(next(at(12, 0), false), Duration::from_secs(5 * 3600));
    assert_eq!(next(at(17, 0), true), RETRY);
    assert_eq!(next(at(21, 55), true), Duration::from_secs(300));
    assert_eq!(next(at(22, 0), false), Duration::from_secs(7200));
}
