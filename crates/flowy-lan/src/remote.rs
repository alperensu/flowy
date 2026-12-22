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

use std::sync::{Arc, Condvar, Mutex};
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

/// Where a command stands. The terminal state carries the result, so a waiter never reads a
/// "done" without its outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum St {
    /// Not judged yet; the waiter may still take it back.
    Pending,
    /// The waiter took it back (it timed out first): it never applies.
    Abandoned,
    /// Passed its last check and is being applied: it cannot be taken back any more.
    Committed,
    Done(CmdOutcome),
}

struct CoreInner {
    exec: RemoteExec,
    st: Mutex<St>,
    cv: Condvar,
}

/// How long a request waits for the result of a command that is already being applied. Past
/// it the answer is [`CmdOutcome::Uncertain`], never a guessed "applied".
const COMMITTED_WAIT: Duration = Duration::from_secs(10);

/// The check the player thread runs. Cloneable; only the first `run` can say "apply".
#[derive(Clone)]
pub struct CoreCheck(Arc<CoreInner>);

impl CoreInner {
    fn lock(&self) -> std::sync::MutexGuard<'_, St> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn pending(&self) -> bool {
        *self.lock() == St::Pending
    }

    /// Ends a command that is still pending (or committed) with `outcome`. False: someone else
    /// ended it first (or the waiter gave up).
    fn settle(&self, outcome: CmdOutcome, from_committed: bool) -> bool {
        let mut g = self.lock();
        let ours = *g == St::Pending || (from_committed && *g == St::Committed);
        if ours {
            *g = St::Done(outcome);
            self.cv.notify_all();
        }
        ours
    }
}

impl CoreCheck {
    /// Judges the command with the player's current generation. True = apply it now. Called
    /// again (or after the waiter gave up) it returns false: a command never applies twice and
    /// never after the sender was told it expired.
    pub fn run(&self, current_gen: u64) -> bool {
        let inner = &self.0;
        if !inner.pending() {
            return false;
        }
        // The permission may read the store: judged while the command can still be taken back,
        // never under the state lock (the waiter is not held by it).
        let verdict = inner.exec.verdict(current_gen);
        let mut g = inner.lock();
        if *g != St::Pending {
            return false;
        }
        let outcome = match verdict {
            Ok(()) if Instant::now() < inner.exec.deadline => CmdOutcome::Applied,
            Ok(()) => CmdOutcome::Expired,
            Err(o) => o,
        };
        *g = St::Done(outcome);
        inner.cv.notify_all();
        outcome == CmdOutcome::Applied
    }

    /// First look of a command that is prepared before it is applied (a handoff: its queue is
    /// read from the store first). Changes nothing on success; a refusal (permission, deadline,
    /// generation) is reported to the sender at once. False: do not even prepare.
    pub fn precheck(&self, current_gen: u64) -> bool {
        let inner = &self.0;
        if !inner.pending() {
            return false;
        }
        match inner.exec.verdict(current_gen) {
            Ok(()) => inner.pending(),
            Err(o) => {
                inner.settle(o, false);
                false
            }
        }
    }

    /// The last decision, taken right before the irreversible change. The permission (which
    /// may block on the store) is judged first, while the command is still pending and the
    /// waiter can still take it back; then the deadline and the waiter's abandonment are judged
    /// in one state transition. True: apply now; the sender is never told "expired" any more
    /// and gets the result from [`CoreCheck::finish`]. False: do not apply (the sender was told
    /// why, or had already given up).
    pub fn commit(&self, current_gen: u64) -> bool {
        let inner = &self.0;
        if !inner.pending() {
            return false;
        }
        if let Err(o) = inner.exec.verdict(current_gen) {
            inner.settle(o, false);
            return false;
        }
        let mut g = inner.lock();
        if *g != St::Pending {
            return false;
        }
        if Instant::now() >= inner.exec.deadline {
            *g = St::Done(CmdOutcome::Expired);
            inner.cv.notify_all();
            return false;
        }
        *g = St::Committed;
        true
    }

    /// Reports how a command really ended: after its commit, or without one when the player
    /// found nothing to apply (nothing changed). Only the first report counts, and nothing is
    /// reported to a waiter that gave up. The outcome is stored with the terminal state.
    pub fn finish(&self, outcome: CmdOutcome) {
        self.0.settle(outcome, true);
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
/// outcome is `Expired` and the check can no longer say "apply". A command that was already
/// committed is waited for a little longer; without its result the answer is `Uncertain`.
pub fn execute_at_core(
    exec: RemoteExec,
    wait: Duration,
    submit: impl FnOnce(CoreCheck) -> bool,
) -> CmdOutcome {
    execute_at_core_with(exec, wait, COMMITTED_WAIT, submit)
}

fn execute_at_core_with(
    exec: RemoteExec,
    wait: Duration,
    committed_wait: Duration,
    submit: impl FnOnce(CoreCheck) -> bool,
) -> CmdOutcome {
    let until = exec.deadline.saturating_duration_since(Instant::now());
    let check = CoreCheck(Arc::new(CoreInner {
        exec,
        st: Mutex::new(St::Pending),
        cv: Condvar::new(),
    }));
    if !submit(check.clone()) {
        let mut g = check.0.lock();
        if let St::Done(o) = *g {
            return o;
        }
        *g = St::Abandoned;
        return CmdOutcome::TargetOffline;
    }
    let inner = &check.0;
    let end = Instant::now() + wait.min(until.max(Duration::from_millis(1)));
    let mut g = inner.lock();
    loop {
        match *g {
            St::Done(o) => return o,
            St::Abandoned => return CmdOutcome::Expired,
            St::Pending | St::Committed => {}
        }
        let now = Instant::now();
        if now >= end {
            break;
        }
        g = inner
            .cv
            .wait_timeout(g, end - now)
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
    if *g == St::Pending {
        // Taken back before the player ran it: it never applies.
        *g = St::Abandoned;
        return CmdOutcome::Expired;
    }
    // Already being applied: never "expired". Its real result is waited for a little longer;
    // a player that does not report in time leaves the outcome unknown.
    let end = Instant::now() + committed_wait;
    loop {
        if let St::Done(o) = *g {
            return o;
        }
        let now = Instant::now();
        if now >= end {
            return CmdOutcome::Uncertain;
        }
        g = inner
            .cv
            .wait_timeout(g, end - now)
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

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

    /// Z4: a command whose permission check blocks (a store read) is still revocable while it
    /// waits: the waiter gives up, the late commit refuses, nothing is applied.
    #[test]
    fn a_blocking_permission_check_happens_before_the_point_of_no_return() {
        let applied = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let (late, finished) = (applied.clone(), done.clone());
        let slow: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(|| {
            std::thread::sleep(Duration::from_millis(400));
            true
        });
        let out = execute_at_core(
            exec(None, Duration::from_secs(5), slow),
            Duration::from_millis(100),
            move |check| {
                std::thread::spawn(move || {
                    if check.commit(0) {
                        late.store(true, Ordering::SeqCst);
                        check.finish(CmdOutcome::Applied);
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
    }

    /// Z4: a committed command whose player never reports is "uncertain", never a guessed
    /// "applied"; a report that comes in time is carried by the terminal state.
    #[test]
    fn a_committed_command_without_a_report_is_uncertain_never_applied() {
        let out = execute_at_core_with(
            exec(None, Duration::from_secs(5), Arc::new(|| true)),
            Duration::from_millis(50),
            Duration::from_millis(150),
            |check| {
                std::thread::spawn(move || {
                    assert!(check.commit(0));
                    // The player stalls and reports far too late.
                    std::thread::sleep(Duration::from_millis(600));
                    check.finish(CmdOutcome::Applied);
                });
                true
            },
        );
        assert_eq!(out, CmdOutcome::Uncertain);
        // Reported after the waiter's first wait but within the committed wait: the real result.
        for real in [CmdOutcome::Applied, CmdOutcome::Unplayable] {
            let out = execute_at_core_with(
                exec(None, Duration::from_secs(5), Arc::new(|| true)),
                Duration::from_millis(50),
                Duration::from_secs(5),
                move |check| {
                    std::thread::spawn(move || {
                        assert!(check.commit(0));
                        std::thread::sleep(Duration::from_millis(200));
                        check.finish(real);
                    });
                    true
                },
            );
            assert_eq!(out, real);
        }
        // A commit past the deadline refuses and says so.
        let out = execute_at_core(
            exec(None, Duration::from_millis(100), Arc::new(|| true)),
            Duration::from_secs(2),
            |check| {
                std::thread::spawn(move || {
                    // Precheck passes while there is time left; the commit comes too late.
                    assert!(check.precheck(0));
                    std::thread::sleep(Duration::from_millis(150));
                    assert!(!check.commit(0));
                });
                true
            },
        );
        assert_eq!(out, CmdOutcome::Expired);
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
