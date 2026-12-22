//! Remote playback commands and where they are judged (R3).
//!
//! Accepting a command on the network is not running it. A command carries the requester (set
//! by the host from the authenticated device, never read from the body), a permission check
//! that reads the live permission state, a host-time deadline and the playback generation the
//! sender saw. All three are checked by [`CoreCheck::run`], which the application calls on its
//! own player thread right before it applies the command (see `AppCommand::Guarded`), so a
//! revoke, a "control off" or a track change that lands after acceptance still wins.
//!
//! Nothing here holds a lock while it waits for the application: the host's gate and the store
//! are free while [`execute_at_core`] blocks, and the wait is bounded.

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::wire::{CmdOutcome, LanRemoteOp};

/// A command accepted by the host, with everything its execution point must check.
pub struct RemoteExec {
    /// The authenticated device that sent it (or [`crate::wire::FROM_HOST`] for a command the
    /// host's own UI sends to a device).
    pub requester: String,
    pub op: LanRemoteOp,
    /// The playback generation the sender saw; `None` = do not care.
    pub expect_gen: Option<u64>,
    /// Host-time deadline.
    pub deadline: Instant,
    /// Reads the live permission state (device still active, control still on, host still
    /// running). Cheap and lock-free on the fast path.
    pub permitted: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl std::fmt::Debug for RemoteExec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteExec")
            .field("requester", &self.requester)
            .field("op", &self.op)
            .field("expect_gen", &self.expect_gen)
            .finish()
    }
}

impl RemoteExec {
    /// The verdict at the execution point. `current_gen` is the player's own playback
    /// generation at this moment. Permission is judged first: a revoked sender never learns
    /// anything else about the player.
    pub fn verdict(&self, current_gen: u64) -> Result<(), CmdOutcome> {
        if !(self.permitted)() {
            return Err(CmdOutcome::Denied);
        }
        if Instant::now() >= self.deadline {
            return Err(CmdOutcome::Expired);
        }
        if self.expect_gen.is_some_and(|g| g != current_gen) {
            return Err(CmdOutcome::Stale);
        }
        Ok(())
    }
}

/// Runs a remote command on the application's player thread.
pub trait RemoteHandler: Send + Sync {
    /// Called on a blocking worker of the host, never on its reactor and never under its gate
    /// or a store lock. Blocks at most a few seconds.
    fn execute(&self, exec: RemoteExec) -> CmdOutcome;

    /// Continues another device's playback here ("Bu cihazda devam et"). `exec` carries the
    /// requester, the deadline and the live permission check exactly as for a command (its `op`
    /// is `Play` and means nothing else); `payload` was validated by the host. Same threading
    /// rules as [`RemoteHandler::execute`]. A handler that does not take handoffs refuses them.
    fn handoff(&self, exec: RemoteExec, payload: crate::handoff::HandoffPayload) -> CmdOutcome {
        let _ = (exec, payload);
        CmdOutcome::Denied
    }
}

const PENDING: u8 = 0;
const DONE: u8 = 1;
const ABANDONED: u8 = 2;
/// The command passed its last check and is being applied: it cannot be taken back any more.
const COMMITTED: u8 = 3;

struct CoreInner {
    exec: RemoteExec,
    state: AtomicU8,
    tx: Mutex<Option<mpsc::Sender<CmdOutcome>>>,
}

/// How long a request waits for the result of a command that is already being applied.
const COMMITTED_WAIT: Duration = Duration::from_secs(10);

/// The check the player thread runs. Cloneable; only the first `run` can say "apply".
#[derive(Clone)]
pub struct CoreCheck(Arc<CoreInner>);

impl CoreCheck {
    /// Judges the command with the player's current generation. True = apply it now. Called
    /// again (or after the waiter gave up) it returns false: a command never applies twice and
    /// never after the sender was told it expired.
    pub fn run(&self, current_gen: u64) -> bool {
        self.decide(current_gen, true)
    }

    /// First look of a command that is prepared before it is applied (a handoff: its queue is
    /// read from the store first). Changes nothing on success; a refusal (permission, deadline,
    /// generation) is reported to the sender at once. False: do not even prepare.
    pub fn precheck(&self, current_gen: u64) -> bool {
        let inner = &self.0;
        if inner.state.load(Ordering::SeqCst) != PENDING {
            return false;
        }
        match inner.exec.verdict(current_gen) {
            Ok(()) => true,
            Err(o) => {
                if inner
                    .state
                    .compare_exchange(PENDING, DONE, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok()
                    && let Some(tx) = inner.tx.lock().unwrap_or_else(|e| e.into_inner()).take()
                {
                    let _ = tx.send(o);
                }
                false
            }
        }
    }

    /// The last decision, taken right before the irreversible change: permission, deadline and
    /// the waiter's abandonment are judged in one state transition. True: apply now, the sender
    /// is never told "expired" any more and gets the result from [`CoreCheck::finish`]. False:
    /// do not apply (the sender was told why).
    pub fn commit(&self, current_gen: u64) -> bool {
        let inner = &self.0;
        if inner
            .state
            .compare_exchange(PENDING, COMMITTED, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return false;
        }
        match inner.exec.verdict(current_gen) {
            Ok(()) => true,
            Err(o) => {
                inner.state.store(DONE, Ordering::SeqCst);
                if let Some(tx) = inner.tx.lock().unwrap_or_else(|e| e.into_inner()).take() {
                    let _ = tx.send(o);
                }
                false
            }
        }
    }

    /// Reports how a command really ended: after its commit, or without one when the player
    /// found nothing to apply (nothing changed). Only the first report counts, and nothing is
    /// reported to a waiter that gave up.
    pub fn finish(&self, outcome: CmdOutcome) {
        let st = &self.0.state;
        let ours = st
            .compare_exchange(COMMITTED, DONE, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
            || st
                .compare_exchange(PENDING, DONE, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok();
        if !ours {
            return;
        }
        if let Some(tx) = self.0.tx.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = tx.send(outcome);
        }
    }

    fn decide(&self, current_gen: u64, report_ok: bool) -> bool {
        let inner = &self.0;
        if inner
            .state
            .compare_exchange(PENDING, DONE, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return false;
        }
        let verdict = inner.exec.verdict(current_gen);
        let outcome = match verdict {
            Ok(()) if !report_ok => return true,
            Ok(()) => CmdOutcome::Applied,
            Err(o) => o,
        };
        if let Some(tx) = inner.tx.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = tx.send(outcome);
        }
        verdict.is_ok()
    }

    pub fn op(&self) -> LanRemoteOp {
        self.0.exec.op
    }

    pub fn requester(&self) -> &str {
        &self.0.exec.requester
    }
}

impl std::fmt::Debug for CoreCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("CoreCheck").field(&self.0.exec).finish()
    }
}

/// Hands the command to the player thread through `submit` and waits (bounded by `wait` and the
/// command's own deadline) for its verdict. `submit` gets the [`CoreCheck`] to run at the
/// execution point; it returns false when the player is not there to take it.
///
/// If the player thread has not judged the command in time, the waiter takes it back: the
/// outcome is `Expired` and the check can no longer say "apply".
pub fn execute_at_core(
    exec: RemoteExec,
    wait: Duration,
    submit: impl FnOnce(CoreCheck) -> bool,
) -> CmdOutcome {
    let (tx, rx) = mpsc::channel();
    let until = exec.deadline.saturating_duration_since(Instant::now());
    let check = CoreCheck(Arc::new(CoreInner {
        exec,
        state: AtomicU8::new(PENDING),
        tx: Mutex::new(Some(tx)),
    }));
    if !submit(check.clone()) {
        check.0.state.store(ABANDONED, Ordering::SeqCst);
        return CmdOutcome::TargetOffline;
    }
    match rx.recv_timeout(wait.min(until.max(Duration::from_millis(1)))) {
        Ok(o) => o,
        Err(_) => {
            // Take it back before the player runs it; if the player got there first, its
            // outcome is already in the channel.
            if check
                .0
                .state
                .compare_exchange(PENDING, ABANDONED, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                CmdOutcome::Expired
            } else {
                if check.0.state.load(Ordering::SeqCst) == COMMITTED {
                    // Already being applied: it is applied, never "expired". The player ends
                    // the change within moments; the bound only keeps a dead player from
                    // holding the request.
                    return rx
                        .recv_timeout(COMMITTED_WAIT)
                        .unwrap_or(CmdOutcome::Applied);
                }
                rx.recv_timeout(Duration::from_millis(500))
                    .unwrap_or(CmdOutcome::Expired)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize};

    fn exec(
        gen_seen: Option<u64>,
        ttl: Duration,
        permitted: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> RemoteExec {
        RemoteExec {
            requester: "d".into(),
            op: LanRemoteOp::Next,
            expect_gen: gen_seen,
            deadline: Instant::now() + ttl,
            permitted,
        }
    }

    #[test]
    fn verdict_orders_permission_deadline_generation() {
        let yes: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(|| true);
        let no: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(|| false);
        assert_eq!(
            exec(Some(1), Duration::from_secs(5), yes.clone()).verdict(1),
            Ok(())
        );
        assert_eq!(
            exec(Some(1), Duration::from_secs(5), yes.clone()).verdict(2),
            Err(CmdOutcome::Stale)
        );
        assert_eq!(
            exec(None, Duration::ZERO, yes).verdict(0),
            Err(CmdOutcome::Expired)
        );
        // A revoked sender gets "denied" even when the command is also late and stale.
        assert_eq!(
            exec(Some(1), Duration::ZERO, no).verdict(9),
            Err(CmdOutcome::Denied)
        );
    }

    /// M2/Y3: a prepared command reports its real result only after its commit, a refusal at
    /// once, and a slow preparation ends in "expired" without any change being applied.
    #[test]
    fn a_committed_command_reports_the_real_result_and_a_late_one_is_not_applied() {
        for real in [CmdOutcome::Applied, CmdOutcome::Unplayable] {
            let out = execute_at_core(
                exec(None, Duration::from_secs(5), Arc::new(|| true)),
                Duration::from_secs(2),
                move |check| {
                    std::thread::spawn(move || {
                        assert!(check.precheck(0));
                        std::thread::sleep(Duration::from_millis(100));
                        assert!(check.commit(0));
                        check.finish(real);
                        // Only the first report counts.
                        check.finish(CmdOutcome::Denied);
                    });
                    true
                },
            );
            assert_eq!(out, real);
        }
        // Refused before the work: told at once.
        let out = execute_at_core(
            exec(None, Duration::from_secs(5), Arc::new(|| false)),
            Duration::from_secs(2),
            |check| {
                std::thread::spawn(move || assert!(!check.precheck(0)));
                true
            },
        );
        assert_eq!(out, CmdOutcome::Denied);
        // Y3: the preparation is slower than the sender's wait: the sender is told "expired"
        // and the late commit refuses, so nothing is applied afterwards.
        let applied = Arc::new(AtomicBool::new(false));
        let late = applied.clone();
        let done = Arc::new(AtomicBool::new(false));
        let finished = done.clone();
        let out = execute_at_core(
            exec(None, Duration::from_secs(5), Arc::new(|| true)),
            Duration::from_millis(50),
            move |check| {
                std::thread::spawn(move || {
                    assert!(check.precheck(0));
                    std::thread::sleep(Duration::from_millis(400));
                    if check.commit(0) {
                        late.store(true, Ordering::SeqCst);
                    }
                    finished.store(true, Ordering::SeqCst);
                });
                true
            },
        );
        assert_eq!(out, CmdOutcome::Expired);
        while !done.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!applied.load(Ordering::SeqCst));
        // Y3: once committed, a slow apply is still answered with its result, never "expired".
        let out = execute_at_core(
            exec(None, Duration::from_secs(5), Arc::new(|| true)),
            Duration::from_millis(250),
            |check| {
                std::thread::spawn(move || {
                    assert!(check.commit(0));
                    std::thread::sleep(Duration::from_millis(900));
                    check.finish(CmdOutcome::Applied);
                });
                true
            },
        );
        assert_eq!(out, CmdOutcome::Applied);
        // The permission is judged again at the commit itself.
        let flip = Arc::new(AtomicBool::new(true));
        let f = flip.clone();
        let permitted: Arc<dyn Fn() -> bool + Send + Sync> =
            Arc::new(move || f.load(Ordering::SeqCst));
        let out = execute_at_core(
            exec(None, Duration::from_secs(5), permitted),
            Duration::from_secs(2),
            move |check| {
                std::thread::spawn(move || {
                    assert!(check.precheck(0));
                    flip.store(false, Ordering::SeqCst);
                    assert!(!check.commit(0));
                });
                true
            },
        );
        assert_eq!(out, CmdOutcome::Denied);
    }

    #[test]
    fn a_check_applies_once_and_not_after_the_waiter_gave_up() {
        let applied = Arc::new(AtomicUsize::new(0));
        let slow_core_ran = Arc::new(AtomicBool::new(false));
        // A core that is too slow: the waiter takes the command back.
        let (a, ran) = (applied.clone(), slow_core_ran.clone());
        let out = execute_at_core(
            exec(None, Duration::from_secs(5), Arc::new(|| true)),
            Duration::from_millis(50),
            move |check| {
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(300));
                    if check.run(0) {
                        a.fetch_add(1, Ordering::SeqCst);
                    }
                    ran.store(true, Ordering::SeqCst);
                });
                true
            },
        );
        assert_eq!(out, CmdOutcome::Expired);
        while !slow_core_ran.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(applied.load(Ordering::SeqCst), 0);
        // A prompt core: applied exactly once, even when run twice.
        let a = applied.clone();
        let out = execute_at_core(
            exec(None, Duration::from_secs(5), Arc::new(|| true)),
            Duration::from_secs(2),
            move |check| {
                std::thread::spawn(move || {
                    for _ in 0..2 {
                        if check.run(0) {
                            a.fetch_add(1, Ordering::SeqCst);
                        }
                    }
                });
                true
            },
        );
        assert_eq!(out, CmdOutcome::Applied);
        assert_eq!(applied.load(Ordering::SeqCst), 1);
        // No player to take it.
        let out = execute_at_core(
            exec(None, Duration::from_secs(5), Arc::new(|| true)),
            Duration::from_secs(1),
            |_| false,
        );
        assert_eq!(out, CmdOutcome::TargetOffline);
    }
}
