//! The host's in-memory live hub: per-device event queues for the `/v2/events` long poll,
//! presence of the devices, the replay windows of remote commands and the rate limits.
//!
//! Everything here is bounded (R5): events per device, bytes per device and overall, devices,
//! command windows per requester and overall. One `std` mutex guards it; no lock is ever held
//! across an `await`, a store call or the wait for the app (R3).

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tokio::sync::Notify;

use crate::wire::{
    CmdOutcome, FROM_HOST, HandoffPayload, LanRemoteOp, LiveEvent, MAX_EVENTS_PER_POLL,
    MAX_QUEUED_COMMANDS_PER_TARGET, PresenceReport,
};

/// Devices with a live queue (also the cap of stored presences).
pub(crate) const MAX_DEVICES: usize = 32;
pub(crate) const MAX_EVENTS_PER_DEVICE: usize = 64;
pub(crate) const MAX_BYTES_PER_DEVICE: usize = 32 * 1024;
#[cfg(test)]
const MAX_TOTAL_BYTES: usize = MAX_DEVICES * MAX_BYTES_PER_DEVICE;
/// `(requester, session)` replay windows overall and per requester, and their length.
pub(crate) const MAX_WINDOWS: usize = 256;
pub(crate) const MAX_SESSIONS_PER_REQUESTER: usize = 8;
pub(crate) const WINDOW_LEN: usize = 128;
/// Rate limits (per device).
pub(crate) const COMMANDS_PER_SEC: usize = 10;
pub(crate) const POLLS_PER_MIN: usize = 300;
pub(crate) const PRESENCE_PER_MIN: usize = 120;
pub(crate) const OPS_BATCHES_PER_MIN: usize = 30;
pub(crate) const OPS_PER_MIN: usize = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum RateKind {
    Command,
    Poll,
    Presence,
    /// `POST /v2/library/ops` requests (weight 1 each).
    LibraryOpsBatch,
    /// Ops inside those requests (weight = op count).
    LibraryOpsCount,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum QueueError {
    /// Too many commands wait for this device.
    Busy,
    /// No more devices can have a queue.
    Full,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Catalog,
    Player,
    Command,
}

struct Queued {
    seq: u64,
    event: LiveEvent,
    bytes: usize,
    kind: Kind,
    /// Commands only: when the host-side deadline passes.
    expires: Option<Instant>,
    /// Commands only: the device's permission epoch when the command was queued. A command
    /// queued under an older epoch than the current one never goes out.
    epoch: u64,
}

#[derive(Default)]
struct DevQueue {
    events: VecDeque<Queued>,
    bytes: usize,
    /// Highest sequence number dropped for capacity: a client behind it lost events.
    floor: u64,
    poll_gen: u64,
    last_poll: Option<Instant>,
    used: u64,
}

#[derive(Default)]
struct Window {
    max_n: u64,
    done: VecDeque<(u64, CmdOutcome)>,
    pending: HashSet<u64>,
    used: u64,
}

/// What a sender's `n` means against the replay window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Begin {
    /// New and in order: run it, then call `finish`.
    Run,
    /// Seen before: answer with the recorded outcome, run nothing.
    Replay(CmdOutcome),
    /// Older than one already seen (or the same one still running): never runs.
    Stale,
}

#[derive(Default)]
struct Inner {
    seq: u64,
    tick: u64,
    queues: HashMap<String, DevQueue>,
    /// Per-device permission epochs (see [`LiveHub::bump_epoch`]); absent = 0.
    epochs: HashMap<String, u64>,
    epoch_seq: u64,
    host_presence: Option<PresenceReport>,
    presence: HashMap<String, (PresenceReport, Instant)>,
    windows: HashMap<(String, String), Window>,
    rates: HashMap<(String, RateKind), VecDeque<Instant>>,
    /// Devices that announced the handoff capability on `hello` (bounded like the queues).
    handoff_caps: HashSet<String>,
    /// Handoffs this host sent to devices and what the device answered (`None`: no answer
    /// yet). Bounded; the lowest command numbers go first.
    handoff_results: HashMap<(String, u64), Option<CmdOutcome>>,
}

const MAX_HANDOFF_RESULTS: usize = 64;

pub(crate) struct LiveHub {
    inner: Mutex<Inner>,
    /// Woken on every push and whenever a device's permission changes.
    pub(crate) notify: Notify,
}

/// What `events_for` found.
pub(crate) struct Delivery {
    pub seq: u64,
    /// The device's permission epoch at delivery.
    pub perm_epoch: u64,
    pub resync: bool,
    pub events: Vec<LiveEvent>,
}

fn size_of(ev: &LiveEvent) -> usize {
    serde_json::to_vec(ev).map(|v| v.len()).unwrap_or(0) + 16
}

impl Inner {
    fn lock_free_queue<'a>(&'a mut self, device: &str) -> Result<&'a mut DevQueue, QueueError> {
        if !self.queues.contains_key(device) {
            if self.queues.len() >= MAX_DEVICES {
                // Make room by dropping the queue that was used least recently and is idle.
                let oldest = self
                    .queues
                    .iter()
                    .filter(|(_, q)| q.events.is_empty())
                    .min_by_key(|(_, q)| q.used)
                    .map(|(k, _)| k.clone());
                match oldest {
                    Some(k) => {
                        self.queues.remove(&k);
                    }
                    None => return Err(QueueError::Full),
                }
            }
            self.queues.insert(device.to_string(), DevQueue::default());
        }
        self.tick += 1;
        let tick = self.tick;
        let q = self.queues.get_mut(device).expect("just inserted");
        q.used = tick;
        Ok(q)
    }
}

#[cfg(test)]
impl Inner {
    fn total_bytes(&self) -> usize {
        self.queues.values().map(|q| q.bytes).sum()
    }
}

impl DevQueue {
    fn remove_kind(&mut self, kind: Kind) {
        let mut kept = VecDeque::with_capacity(self.events.len());
        for e in self.events.drain(..) {
            if e.kind == kind {
                self.bytes = self.bytes.saturating_sub(e.bytes);
            } else {
                kept.push_back(e);
            }
        }
        self.events = kept;
    }

    /// Drops the one handoff of `session` and command number `n` that no poll has taken yet;
    /// returns how many were dropped (0 or 1). Other handoffs stay.
    fn remove_handoff(&mut self, session: &str, n: u64) -> usize {
        let before = self.events.len();
        let mut kept = VecDeque::with_capacity(before);
        for e in self.events.drain(..) {
            if matches!(&e.event, LiveEvent::Handoff { session: s, n: m, .. } if s == session && *m == n)
            {
                self.bytes = self.bytes.saturating_sub(e.bytes);
            } else {
                kept.push_back(e);
            }
        }
        self.events = kept;
        before - self.events.len()
    }

    fn push(&mut self, e: Queued) {
        self.bytes += e.bytes;
        self.events.push_back(e);
        // Bounded: the oldest events go first and the client is told it lost something.
        while self.events.len() > MAX_EVENTS_PER_DEVICE || self.bytes > MAX_BYTES_PER_DEVICE {
            let Some(old) = self.events.pop_front() else {
                break;
            };
            self.bytes = self.bytes.saturating_sub(old.bytes);
            self.floor = self.floor.max(old.seq);
        }
    }

    fn commands(&self) -> usize {
        self.events
            .iter()
            .filter(|e| e.kind == Kind::Command)
            .count()
    }
}

impl LiveHub {
    pub(crate) fn new() -> Self {
        Self {
            inner: Mutex::new(Inner::default()),
            notify: Notify::new(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    // ----- pushes -----

    /// Tells every known device the catalog moved. A newer hint replaces the older one.
    #[cfg(test)]
    pub(crate) fn push_catalog(&self, revision: i64) {
        self.push_catalog_with(revision, None);
    }

    /// [`LiveHub::push_catalog`] with the account change counter (shown only to devices that
    /// may edit, see `events_for_edits`).
    pub(crate) fn push_catalog_with(&self, revision: i64, account_revision: Option<i64>) {
        let mut g = self.lock();
        g.seq += 1;
        let seq = g.seq;
        let ev = LiveEvent::CatalogHint {
            revision,
            account_revision,
        };
        let bytes = size_of(&ev);
        for q in g.queues.values_mut() {
            q.remove_kind(Kind::Catalog);
            q.push(Queued {
                seq,
                event: ev.clone(),
                bytes,
                kind: Kind::Catalog,
                expires: None,
                epoch: 0,
            });
        }
        drop(g);
        self.notify.notify_waiters();
    }

    /// Stores the host's presence and offers it to every known device (the route filters it
    /// by permission when it is delivered).
    pub(crate) fn push_host_presence(&self, p: PresenceReport) {
        let mut g = self.lock();
        g.seq += 1;
        let seq = g.seq;
        let ev = LiveEvent::Player {
            from: FROM_HOST.to_string(),
            presence: p.clone(),
        };
        g.host_presence = Some(p);
        let bytes = size_of(&ev);
        for q in g.queues.values_mut() {
            q.remove_kind(Kind::Player);
            q.push(Queued {
                seq,
                event: ev.clone(),
                bytes,
                kind: Kind::Player,
                expires: None,
                epoch: 0,
            });
        }
        drop(g);
        self.notify.notify_waiters();
    }

    pub(crate) fn host_presence(&self) -> Option<PresenceReport> {
        self.lock().host_presence.clone()
    }

    /// Queues a command for a device (the host asking the device to run it).
    pub(crate) fn push_command(
        &self,
        device: &str,
        session: &str,
        n: u64,
        deadline: Instant,
        expect_gen: Option<u64>,
        op: LanRemoteOp,
    ) -> Result<(), QueueError> {
        let mut g = self.lock();
        let seq_next = g.seq + 1;
        {
            let q = g.lock_free_queue(device)?;
            if q.commands() >= MAX_QUEUED_COMMANDS_PER_TARGET {
                return Err(QueueError::Busy);
            }
        }
        g.seq = seq_next;
        let epoch = g.epochs.get(device).copied().unwrap_or(0);
        let ev = LiveEvent::Command {
            session: session.to_string(),
            n,
            ttl_ms: 0,
            expect_gen,
            perm_epoch: epoch,
            op,
        };
        let bytes = size_of(&ev);
        let q = g.lock_free_queue(device)?;
        q.push(Queued {
            seq: seq_next,
            event: ev,
            bytes,
            kind: Kind::Command,
            expires: Some(deadline),
            epoch,
        });
        drop(g);
        self.notify.notify_waiters();
        Ok(())
    }

    /// Queues a handoff for a device (the host asking the device to continue its playback).
    /// It counts, expires and dies with the permission epoch like a command.
    pub(crate) fn push_handoff(
        &self,
        device: &str,
        session: &str,
        n: u64,
        deadline: Instant,
        payload: HandoffPayload,
    ) -> Result<(), QueueError> {
        let mut g = self.lock();
        let seq_next = g.seq + 1;
        {
            let q = g.lock_free_queue(device)?;
            if q.commands() >= MAX_QUEUED_COMMANDS_PER_TARGET {
                return Err(QueueError::Busy);
            }
        }
        g.seq = seq_next;
        while g.handoff_results.len() >= MAX_HANDOFF_RESULTS {
            let Some(oldest) = g.handoff_results.keys().min_by_key(|(_, n)| *n).cloned() else {
                break;
            };
            g.handoff_results.remove(&oldest);
        }
        g.handoff_results.insert((device.to_string(), n), None);
        let epoch = g.epochs.get(device).copied().unwrap_or(0);
        let ev = LiveEvent::Handoff {
            session: session.to_string(),
            n,
            ttl_ms: 0,
            perm_epoch: epoch,
            payload,
        };
        let bytes = size_of(&ev);
        let q = g.lock_free_queue(device)?;
        q.push(Queued {
            seq: seq_next,
            event: ev,
            bytes,
            kind: Kind::Command,
            expires: Some(deadline),
            epoch,
        });
        drop(g);
        self.notify.notify_waiters();
        Ok(())
    }

    /// Takes back the handoff (`session`, `n`) queued for a device if its poll has not picked
    /// it up yet; other handoffs of the device stay. True: it was withdrawn (a handoff the
    /// device already took cannot be called back).
    pub(crate) fn cancel_handoff(&self, device: &str, session: &str, n: u64) -> bool {
        let mut g = self.lock();
        let removed = g
            .queues
            .get_mut(device)
            .is_some_and(|q| q.remove_handoff(session, n) > 0);
        if removed {
            g.handoff_results.remove(&(device.to_string(), n));
        }
        removed
    }

    /// The device answered a handoff this host sent. Only a pending, unanswered one takes it.
    pub(crate) fn record_handoff_result(&self, device: &str, n: u64, outcome: CmdOutcome) -> bool {
        let mut g = self.lock();
        match g.handoff_results.get_mut(&(device.to_string(), n)) {
            Some(slot @ None) => {
                *slot = Some(outcome);
                true
            }
            _ => false,
        }
    }

    /// The device's answer to handoff `n`, once; `None` while there is none.
    pub(crate) fn take_handoff_result(&self, device: &str, n: u64) -> Option<CmdOutcome> {
        let mut g = self.lock();
        let key = (device.to_string(), n);
        let answered = matches!(g.handoff_results.get(&key), Some(Some(_)));
        if answered {
            g.handoff_results.remove(&key).flatten()
        } else {
            None
        }
    }

    /// Stops tracking handoff `n` (the sender gave up).
    pub(crate) fn forget_handoff(&self, device: &str, n: u64) {
        self.lock().handoff_results.remove(&(device.to_string(), n));
    }

    /// The device said on `hello` whether it can take a handoff.
    pub(crate) fn note_handoff_cap(&self, device: &str, capable: bool) {
        let mut g = self.lock();
        if !capable {
            g.handoff_caps.remove(device);
        } else if g.handoff_caps.contains(device) || g.handoff_caps.len() < MAX_DEVICES * 2 {
            g.handoff_caps.insert(device.to_string());
        }
    }

    pub(crate) fn handoff_capable(&self, device: &str) -> bool {
        self.lock().handoff_caps.contains(device)
    }

    // ----- delivery -----

    /// What a device's long poll may return now. Events the client already has (`seq <= since`)
    /// are dropped from the queue; commands past their deadline never go out; `control` false
    /// hides player and command events (they are not removed: the permission may come back).
    #[cfg(test)]
    pub(crate) fn events_for(
        &self,
        device: &str,
        since: u64,
        control: bool,
        now: Instant,
    ) -> Result<Delivery, QueueError> {
        self.events_for_edits(device, since, control, false, now)
    }

    /// [`LiveHub::events_for`]; `edits` says whether the device may see the account counter of
    /// a catalog hint (a device without the edit permission never learns it).
    pub(crate) fn events_for_edits(
        &self,
        device: &str,
        since: u64,
        control: bool,
        edits: bool,
        now: Instant,
    ) -> Result<Delivery, QueueError> {
        let mut g = self.lock();
        let seq_now = g.seq;
        let epoch = g.epochs.get(device).copied().unwrap_or(0);
        let q = g.lock_free_queue(device)?;
        let resync = since > seq_now || since < q.floor;
        if resync {
            // The queue is a fresh start; the route sends a snapshot.
            q.events.clear();
            q.bytes = 0;
            q.floor = 0;
            return Ok(Delivery {
                seq: seq_now,
                perm_epoch: epoch,
                resync: true,
                events: Vec::new(),
            });
        }
        // The client has everything up to `since`.
        let mut kept = VecDeque::with_capacity(q.events.len());
        let mut bytes = 0;
        for e in q.events.drain(..) {
            let expired = e.expires.is_some_and(|d| d <= now);
            // A command queued under an older permission epoch is dead for good.
            let stale = e.kind == Kind::Command && e.epoch != epoch;
            if e.seq > since && !expired && !stale {
                bytes += e.bytes;
                kept.push_back(e);
            }
        }
        q.events = kept;
        q.bytes = bytes;
        let mut out = Vec::new();
        for e in &q.events {
            if out.len() >= MAX_EVENTS_PER_POLL {
                break;
            }
            let visible = match e.kind {
                Kind::Catalog => true,
                Kind::Player | Kind::Command => control,
            };
            if !visible {
                continue;
            }
            out.push(match (&e.event, e.expires) {
                (
                    LiveEvent::Command {
                        session,
                        n,
                        expect_gen,
                        perm_epoch,
                        op,
                        ..
                    },
                    Some(deadline),
                ) => LiveEvent::Command {
                    session: session.clone(),
                    n: *n,
                    ttl_ms: deadline.saturating_duration_since(now).as_millis() as u64,
                    expect_gen: *expect_gen,
                    perm_epoch: *perm_epoch,
                    op: *op,
                },
                (
                    LiveEvent::Handoff {
                        session,
                        n,
                        perm_epoch,
                        payload,
                        ..
                    },
                    Some(deadline),
                ) => LiveEvent::Handoff {
                    session: session.clone(),
                    n: *n,
                    ttl_ms: deadline.saturating_duration_since(now).as_millis() as u64,
                    perm_epoch: *perm_epoch,
                    payload: payload.clone(),
                },
                (LiveEvent::CatalogHint { revision, .. }, _) if !edits => LiveEvent::CatalogHint {
                    revision: *revision,
                    account_revision: None,
                },
                (other, _) => other.clone(),
            });
        }
        // The sequence the client may ask from next time: events hidden by permission are
        // skipped for it too (they are not queued for it any more than for another device).
        let seq = if out.len() >= MAX_EVENTS_PER_POLL {
            q.events
                .iter()
                .filter(|e| match e.kind {
                    Kind::Catalog => true,
                    _ => control,
                })
                .nth(MAX_EVENTS_PER_POLL - 1)
                .map_or(seq_now, |e| e.seq)
        } else {
            seq_now
        };
        Ok(Delivery {
            seq,
            perm_epoch: epoch,
            resync: false,
            events: out,
        })
    }

    /// Anything visible waiting (used to decide whether to answer a poll at once).
    pub(crate) fn has_news(&self, device: &str, since: u64, control: bool, now: Instant) -> bool {
        let g = self.lock();
        if since > g.seq {
            return true;
        }
        let Some(q) = g.queues.get(device) else {
            return false;
        };
        if since < q.floor {
            return true;
        }
        q.events.iter().any(|e| {
            e.seq > since
                && !e.expires.is_some_and(|d| d <= now)
                && match e.kind {
                    Kind::Catalog => true,
                    _ => control,
                }
        })
    }

    // ----- long poll bookkeeping -----

    /// Marks a new long poll of the device and wakes the older one, which sees `poll_current`
    /// turn false and ends at once (so a device never holds more than one open poll).
    pub(crate) fn begin_poll(&self, device: &str, now: Instant) -> Result<u64, QueueError> {
        let mut g = self.lock();
        let q = g.lock_free_queue(device)?;
        q.poll_gen += 1;
        q.last_poll = Some(now);
        let poll_gen = q.poll_gen;
        drop(g);
        self.notify.notify_waiters();
        Ok(poll_gen)
    }

    pub(crate) fn poll_current(&self, device: &str, poll_gen: u64) -> bool {
        self.lock()
            .queues
            .get(device)
            .is_some_and(|q| q.poll_gen == poll_gen)
    }

    pub(crate) fn touch_poll(&self, device: &str, now: Instant) {
        if let Some(q) = self.lock().queues.get_mut(device) {
            q.last_poll = Some(now);
        }
    }

    /// The device polled within `within` (it is reachable for a command).
    pub(crate) fn polled_within(&self, device: &str, within: Duration, now: Instant) -> bool {
        self.lock()
            .queues
            .get(device)
            .and_then(|q| q.last_poll)
            .is_some_and(|t| now.saturating_duration_since(t) <= within)
    }

    /// Some device polled within `within`.
    pub(crate) fn anyone_polled_within(&self, within: Duration, now: Instant) -> bool {
        self.lock().queues.values().any(|q| {
            q.last_poll
                .is_some_and(|t| now.saturating_duration_since(t) <= within)
        })
    }

    // ----- presence -----

    pub(crate) fn set_presence(&self, device: &str, p: PresenceReport) -> Result<(), QueueError> {
        let mut g = self.lock();
        if !g.presence.contains_key(device) && g.presence.len() >= MAX_DEVICES {
            return Err(QueueError::Full);
        }
        g.presence.insert(device.to_string(), (p, Instant::now()));
        Ok(())
    }

    pub(crate) fn presence_of(&self, device: &str) -> Option<(PresenceReport, Instant)> {
        self.lock().presence.get(device).cloned()
    }

    /// Forgets everything held for a device (revoked, control turned off, forgotten): its
    /// presence, its queue (so no command waits for it) and its replay windows.
    pub(crate) fn drop_device(&self, device: &str) {
        let mut g = self.lock();
        g.presence.remove(device);
        g.queues.remove(device);
        g.epochs.remove(device);
        g.handoff_caps.remove(device);
        g.handoff_results.retain(|(d, _), _| d != device);
        g.windows.retain(|(r, _), _| r != device);
        g.rates.retain(|(d, _), _| d != device);
        drop(g);
        self.notify.notify_waiters();
    }

    /// Control was turned off: presence and queued commands go; the queue itself (and the
    /// catalog hints in it) stays.
    pub(crate) fn drop_control_state(&self, device: &str) {
        let mut g = self.lock();
        g.presence.remove(device);
        if let Some(q) = g.queues.get_mut(device) {
            q.remove_kind(Kind::Command);
            q.remove_kind(Kind::Player);
        }
        g.windows.retain(|(r, _), _| r != device);
        drop(g);
        self.notify.notify_waiters();
    }

    // ----- permission epochs -----

    /// The device's permission changed (control on or off): every command queued under the
    /// old epoch is dead, and the epoch the device is told about moves.
    pub(crate) fn bump_epoch(&self, device: &str) -> u64 {
        let mut g = self.lock();
        g.epoch_seq += 1;
        let e = g.epoch_seq;
        g.epochs.insert(device.to_string(), e);
        drop(g);
        self.notify.notify_waiters();
        e
    }

    pub(crate) fn epoch_of(&self, device: &str) -> u64 {
        self.lock().epochs.get(device).copied().unwrap_or(0)
    }

    // ----- replay windows -----

    /// The replay-window key for a `/v2/handoff` session. Handoffs keep their own window so a
    /// client that numbers its commands and handoffs separately never sees one replayed as the
    /// other (sessions are UUIDs, so the prefix cannot meet a real `/v2/remote` session).
    pub(crate) fn handoff_window(session: &str) -> String {
        format!("handoff:{session}")
    }

    pub(crate) fn begin_command(&self, requester: &str, session: &str, n: u64) -> Begin {
        let mut g = self.lock();
        g.tick += 1;
        let tick = g.tick;
        let key = (requester.to_string(), session.to_string());
        if !g.windows.contains_key(&key) {
            // Bounded: per requester, then overall; the least recently used window goes.
            let mine: Vec<(u64, (String, String))> = g
                .windows
                .iter()
                .filter(|((r, _), _)| r == requester)
                .map(|(k, w)| (w.used, k.clone()))
                .collect();
            if mine.len() >= MAX_SESSIONS_PER_REQUESTER
                && let Some((_, k)) = mine.into_iter().min_by_key(|(u, _)| *u)
            {
                g.windows.remove(&k);
            }
            if g.windows.len() >= MAX_WINDOWS
                && let Some(k) = g
                    .windows
                    .iter()
                    .min_by_key(|(_, w)| w.used)
                    .map(|(k, _)| k.clone())
            {
                g.windows.remove(&k);
            }
            g.windows.insert(key.clone(), Window::default());
        }
        let w = g.windows.get_mut(&key).expect("just inserted");
        w.used = tick;
        if let Some((_, o)) = w.done.iter().find(|(m, _)| *m == n) {
            return Begin::Replay(*o);
        }
        if w.pending.contains(&n) || n < w.max_n || (n == w.max_n && w.max_n != 0) {
            return Begin::Stale;
        }
        w.max_n = n;
        w.pending.insert(n);
        Begin::Run
    }

    pub(crate) fn finish_command(
        &self,
        requester: &str,
        session: &str,
        n: u64,
        outcome: CmdOutcome,
    ) {
        let mut g = self.lock();
        if let Some(w) = g
            .windows
            .get_mut(&(requester.to_string(), session.to_string()))
        {
            w.pending.remove(&n);
            w.done.push_back((n, outcome));
            while w.done.len() > WINDOW_LEN {
                w.done.pop_front();
            }
        }
    }

    // ----- rate limits -----

    /// Counts one use of `kind` by `device`; false when it is over its budget.
    pub(crate) fn allow(&self, device: &str, kind: RateKind, now: Instant) -> bool {
        self.allow_n(device, kind, 1, now)
    }

    /// Counts `weight` uses at once; false (and nothing counted) when that would pass the budget.
    pub(crate) fn allow_n(
        &self,
        device: &str,
        kind: RateKind,
        weight: usize,
        now: Instant,
    ) -> bool {
        let (limit, span) = match kind {
            RateKind::LibraryOpsBatch => (OPS_BATCHES_PER_MIN, Duration::from_secs(60)),
            RateKind::LibraryOpsCount => (OPS_PER_MIN, Duration::from_secs(60)),
            RateKind::Command => (COMMANDS_PER_SEC, Duration::from_secs(1)),
            RateKind::Poll => (POLLS_PER_MIN, Duration::from_secs(60)),
            RateKind::Presence => (PRESENCE_PER_MIN, Duration::from_secs(60)),
        };
        let mut g = self.lock();
        let hits = g.rates.entry((device.to_string(), kind)).or_default();
        while hits
            .front()
            .is_some_and(|t| now.saturating_duration_since(*t) >= span)
        {
            hits.pop_front();
        }
        if hits.len() + weight > limit {
            return false;
        }
        for _ in 0..weight {
            hits.push_back(now);
        }
        true
    }

    // ----- introspection (tests) -----

    #[cfg(test)]
    pub(crate) fn stats(&self) -> (usize, usize, usize, usize) {
        let g = self.lock();
        (
            g.queues.len(),
            g.total_bytes(),
            g.windows.len(),
            g.presence.len(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> Instant {
        Instant::now()
    }

    fn cmd(hub: &LiveHub, dev: &str, n: u64) -> Result<(), QueueError> {
        hub.push_command(
            dev,
            "11111111-1111-4111-8111-111111111111",
            n,
            now() + Duration::from_secs(5),
            None,
            LanRemoteOp::Next,
        )
    }

    #[test]
    fn catalog_hints_coalesce_and_are_acked_by_since() {
        let hub = LiveHub::new();
        hub.events_for("d", 0, true, now()).unwrap();
        hub.push_catalog(1);
        hub.push_catalog(2);
        let d = hub.events_for("d", 0, true, now()).unwrap();
        assert_eq!(
            d.events,
            vec![LiveEvent::CatalogHint {
                revision: 2,
                account_revision: None
            }]
        );
        assert!(!d.resync);
        // Acknowledged by `since`: nothing is delivered twice.
        let d2 = hub.events_for("d", d.seq, true, now()).unwrap();
        assert!(d2.events.is_empty());
    }

    /// Y4: only the named handoff is withdrawn; another one, commands and hints stay. The
    /// device's answer is recorded once, for a pending handoff only.
    #[test]
    fn a_pending_handoff_is_withdrawn_by_session_and_number_and_answers_are_bound_to_it() {
        let hub = LiveHub::new();
        const S1: &str = "11111111-1111-4111-8111-111111111111";
        const S2: &str = "22222222-2222-4222-8222-222222222222";
        hub.events_for("d", 0, true, now()).unwrap();
        cmd(&hub, "d", 1).unwrap();
        let payload = || HandoffPayload {
            tracks: vec![crate::wire::HandoffTrack {
                provider: "ytmusic".into(),
                id: "ytvideo0001".into(),
                title: "T".into(),
                artist: String::new(),
                duration_ms: None,
            }],
            index: 0,
            position_ms: 0,
            playing: true,
            repeat: "off".into(),
        };
        let push = |n| {
            hub.push_handoff("d", S1, n, now() + Duration::from_secs(5), payload())
                .unwrap()
        };
        push(2);
        push(3);
        // Wrong session or number withdraws nothing.
        assert!(!hub.cancel_handoff("d", S2, 2));
        assert!(!hub.cancel_handoff("d", S1, 9));
        assert!(hub.cancel_handoff("d", S1, 2));
        assert!(!hub.cancel_handoff("d", S1, 2));
        let d = hub.events_for("d", 0, true, now()).unwrap();
        let handoffs: Vec<_> = d
            .events
            .iter()
            .filter_map(|e| match e {
                LiveEvent::Handoff { n, .. } => Some(*n),
                _ => None,
            })
            .collect();
        assert_eq!(handoffs, [3]);
        assert_eq!(d.events.len(), 2);
        // Answers: not for a withdrawn or unknown handoff, once for a pending one.
        assert!(!hub.record_handoff_result("d", 2, CmdOutcome::Applied));
        assert!(!hub.record_handoff_result("other", 3, CmdOutcome::Applied));
        assert_eq!(hub.take_handoff_result("d", 3), None);
        assert!(hub.record_handoff_result("d", 3, CmdOutcome::Unplayable));
        assert!(!hub.record_handoff_result("d", 3, CmdOutcome::Applied));
        assert_eq!(
            hub.take_handoff_result("d", 3),
            Some(CmdOutcome::Unplayable)
        );
        assert_eq!(hub.take_handoff_result("d", 3), None);
    }

    #[test]
    fn control_hides_player_and_command_events() {
        let hub = LiveHub::new();
        hub.events_for("d", 0, false, now()).unwrap();
        hub.push_host_presence(PresenceReport::private_only(true));
        cmd(&hub, "d", 1).unwrap();
        hub.push_catalog(3);
        let d = hub.events_for("d", 0, false, now()).unwrap();
        assert_eq!(
            d.events,
            vec![LiveEvent::CatalogHint {
                revision: 3,
                account_revision: None
            }]
        );
        let d = hub.events_for("d", 0, true, now()).unwrap();
        assert_eq!(d.events.len(), 3);
    }

    #[test]
    fn a_since_the_host_no_longer_holds_asks_for_a_resync() {
        let hub = LiveHub::new();
        hub.events_for("d", 0, true, now()).unwrap();
        hub.push_catalog(1);
        // Newer than the host knows (the host restarted): explicit resync, empty queue.
        let d = hub.events_for("d", 99, true, now()).unwrap();
        assert!(d.resync && d.events.is_empty());
        // A client at the current sequence is not asked to resync.
        let d = hub.events_for("d", d.seq, true, now()).unwrap();
        assert!(!d.resync);
        // The event queue never grows past its caps whatever is pushed.
        for i in 0..500u64 {
            let _ = cmd(&hub, "d", i);
            hub.push_catalog(i as i64);
            hub.push_host_presence(PresenceReport::private_only(true));
        }
        let (_, bytes, _, _) = hub.stats();
        assert!(bytes <= MAX_BYTES_PER_DEVICE);
    }

    #[test]
    fn queued_commands_are_capped_and_expire() {
        let hub = LiveHub::new();
        for n in 0..MAX_QUEUED_COMMANDS_PER_TARGET as u64 {
            cmd(&hub, "d", n).unwrap();
        }
        assert_eq!(cmd(&hub, "d", 99), Err(QueueError::Busy));
        // Past the deadline nothing is delivered.
        let late = now() + Duration::from_secs(60);
        let d = hub.events_for("d", 0, true, late).unwrap();
        assert!(d.events.is_empty());
    }

    #[test]
    fn dropping_control_state_clears_commands_and_presence() {
        let hub = LiveHub::new();
        cmd(&hub, "d", 1).unwrap();
        hub.set_presence("d", PresenceReport::private_only(true))
            .unwrap();
        hub.drop_control_state("d");
        assert!(hub.presence_of("d").is_none());
        assert!(
            hub.events_for("d", 0, true, now())
                .unwrap()
                .events
                .is_empty()
        );
    }

    #[test]
    fn the_replay_window_orders_and_replays() {
        let hub = LiveHub::new();
        let s = "11111111-1111-4111-8111-111111111111";
        assert_eq!(hub.begin_command("a", s, 2), Begin::Run);
        // The same n while it still runs, and an older n, never run.
        assert_eq!(hub.begin_command("a", s, 2), Begin::Stale);
        assert_eq!(hub.begin_command("a", s, 1), Begin::Stale);
        hub.finish_command("a", s, 2, CmdOutcome::Applied);
        assert_eq!(
            hub.begin_command("a", s, 2),
            Begin::Replay(CmdOutcome::Applied)
        );
        assert_eq!(hub.begin_command("a", s, 3), Begin::Run);
        // Another requester has its own window.
        assert_eq!(hub.begin_command("b", s, 1), Begin::Run);
        // Handoffs have their own window: the same n as a command still runs.
        let h = LiveHub::handoff_window(s);
        assert_eq!(hub.begin_command("a", &h, 3), Begin::Run);
        hub.finish_command("a", &h, 3, CmdOutcome::Denied);
        assert_eq!(
            hub.begin_command("a", &h, 3),
            Begin::Replay(CmdOutcome::Denied)
        );
        assert_eq!(hub.begin_command("a", s, 3), Begin::Stale);
    }

    #[test]
    fn windows_and_devices_are_bounded() {
        let hub = LiveHub::new();
        // One requester cannot hold more than its share of sessions.
        for i in 0..40 {
            let s = format!("00000000-0000-4000-8000-{i:012}");
            assert_eq!(hub.begin_command("a", &s, 1), Begin::Run);
        }
        let (_, _, windows, _) = hub.stats();
        assert!(windows <= MAX_SESSIONS_PER_REQUESTER, "{windows}");
        // Many requesters fill the global cap, never beyond.
        for r in 0..(MAX_WINDOWS + 50) {
            let s = format!("00000000-0000-4000-8000-{r:012}");
            hub.begin_command(&format!("r{r}"), &s, 1);
        }
        assert!(hub.stats().2 <= MAX_WINDOWS);
        // Device queues and presences are capped.
        let hub = LiveHub::new();
        for i in 0..(MAX_DEVICES + 10) {
            let _ = hub.events_for(&format!("d{i}"), 0, true, now());
            let _ = hub.set_presence(&format!("d{i}"), PresenceReport::private_only(true));
        }
        let (queues, bytes, _, presences) = hub.stats();
        assert!(queues <= MAX_DEVICES && presences <= MAX_DEVICES);
        assert!(bytes <= MAX_TOTAL_BYTES);
    }

    #[test]
    fn rate_limits_apply_per_device() {
        let hub = LiveHub::new();
        let t = now();
        for _ in 0..COMMANDS_PER_SEC {
            assert!(hub.allow("a", RateKind::Command, t));
        }
        assert!(!hub.allow("a", RateKind::Command, t));
        assert!(hub.allow("b", RateKind::Command, t));
        // A second later the budget is back.
        assert!(hub.allow("a", RateKind::Command, t + Duration::from_millis(1100)));
    }

    #[test]
    fn a_command_queued_under_an_older_epoch_never_goes_out() {
        let hub = LiveHub::new();
        cmd(&hub, "d", 1).unwrap();
        let before = hub.epoch_of("d");
        let e = hub.bump_epoch("d");
        assert_ne!(e, before);
        // Control comes back (the epoch moved twice): the old command is still dead.
        let d = hub.events_for("d", 0, true, now()).unwrap();
        assert!(d.events.is_empty());
        assert_eq!(d.perm_epoch, e);
        // A command queued now carries the new epoch and goes out.
        cmd(&hub, "d", 2).unwrap();
        let d = hub.events_for("d", 0, true, now()).unwrap();
        assert!(matches!(
            d.events.as_slice(),
            [LiveEvent::Command { perm_epoch, .. }] if *perm_epoch == e
        ));
        // A revoked device starts from nothing again.
        hub.drop_device("d");
        assert_eq!(hub.epoch_of("d"), 0);
    }

    #[test]
    fn a_newer_poll_replaces_the_older_one() {
        let hub = LiveHub::new();
        let a = hub.begin_poll("d", now()).unwrap();
        assert!(hub.poll_current("d", a));
        let b = hub.begin_poll("d", now()).unwrap();
        assert!(!hub.poll_current("d", a) && hub.poll_current("d", b));
    }
}
