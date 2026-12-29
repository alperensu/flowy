//! The pairing window (a single-use code), its attempt limit, the per-IP rate limit and the
//! owner-approval hook.

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::Mutex;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use subtle::ConstantTimeEq;

use crate::wire::{CODE_DIGITS, MAX_WRONG_CODES, PAIR_RATE_PER_MIN};

/// What the owner is asked to approve.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairApproval {
    /// The label the device gave itself (cleaned).
    pub label: String,
    pub peer: IpAddr,
    /// The pairing announces a phone identity an existing active device holds: that device's
    /// label. Approving means the owner agrees it is replaced (revoked) by the new pairing.
    pub replaces: Option<String>,
}

/// Asks the owner whether a device may pair. Called on a blocking thread; return `false` to
/// refuse. Implementations should give up on their own after a while.
pub trait PairApprover: Send + Sync + 'static {
    fn approve(&self, request: &PairApproval) -> bool;

    /// The owner's full answer: whether to pair and whether the new device may also drive this
    /// computer's playback. The default approves with control on (what an approver that only
    /// knows yes/no gives).
    fn decide(&self, request: &PairApproval) -> PairDecision {
        PairDecision {
            approved: self.approve(request),
            allow_control: true,
            allow_edit: false,
        }
    }
}

/// The owner's answer to a pairing request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PairDecision {
    pub approved: bool,
    /// The device may drive playback (the "Çalmayı yönetebilir" switch of the dialog).
    pub allow_control: bool,
    /// The device may edit the shared account ("Kitaplığı düzenleyebilir", off unless chosen).
    pub allow_edit: bool,
}

/// Approves or refuses every request (tests, or a headless host).
pub struct FixedApprover(pub bool);

impl PairApprover for FixedApprover {
    fn approve(&self, _request: &PairApproval) -> bool {
        self.0
    }
}

/// A question waiting for the owner. Answer with [`ApprovalRequest::respond`]; dropping it
/// refuses.
pub struct ApprovalRequest {
    pub info: PairApproval,
    reply: mpsc::SyncSender<PairDecision>,
}

impl ApprovalRequest {
    /// Approves or refuses; an approved device may drive playback.
    pub fn respond(self, allow: bool) {
        self.respond_with(allow, true);
    }

    /// Approves or refuses, with the owner's choice for the control permission.
    pub fn respond_with(self, allow: bool, allow_control: bool) {
        self.respond_with_edit(allow, allow_control, false);
    }

    /// Approves or refuses, with the owner's choices for the control and the edit permission.
    pub fn respond_with_edit(self, allow: bool, allow_control: bool, allow_edit: bool) {
        let _ = self.reply.send(PairDecision {
            approved: allow,
            allow_control: allow && allow_control,
            allow_edit: allow && allow_edit,
        });
    }
}

/// Approver that forwards each request over a channel for the UI to answer.
pub struct ChannelApprover {
    tx: Mutex<mpsc::Sender<ApprovalRequest>>,
    timeout: Duration,
}

impl ChannelApprover {
    /// `timeout`: how long the owner has to answer before the request is refused.
    pub fn new(timeout: Duration) -> (Self, mpsc::Receiver<ApprovalRequest>) {
        let (tx, rx) = mpsc::channel();
        (
            Self {
                tx: Mutex::new(tx),
                timeout,
            },
            rx,
        )
    }
}

impl PairApprover for ChannelApprover {
    fn approve(&self, request: &PairApproval) -> bool {
        self.decide(request).approved
    }

    fn decide(&self, request: &PairApproval) -> PairDecision {
        let (reply, answer) = mpsc::sync_channel(1);
        let sent = self
            .tx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .send(ApprovalRequest {
                info: request.clone(),
                reply,
            })
            .is_ok();
        let refused = PairDecision {
            approved: false,
            allow_control: false,
            allow_edit: false,
        };
        if !sent {
            return refused;
        }
        answer.recv_timeout(self.timeout).unwrap_or(refused)
    }
}

/// How a pairing attempt ended before approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Attempt {
    /// The code matched; the window is consumed.
    Accepted,
    /// No window is open (never opened, closed, locked out or already used).
    Closed,
    Expired,
    Wrong,
    RateLimited,
}

struct Window {
    code: String,
    expires: Instant,
    wrong: u32,
}

/// A code the host shows to its owner.
#[derive(Clone, PartialEq, Eq)]
pub struct PairingOffer {
    pub code: String,
    pub valid_for: Duration,
    /// The instant the window closes: whoever shows the code counts down to this one.
    pub expires: Instant,
}

impl std::fmt::Debug for PairingOffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PairingOffer")
            .field("code", &"<gizli>")
            .field("valid_for", &self.valid_for)
            .finish()
    }
}

pub struct Pairing {
    window: Mutex<Option<Window>>,
    /// Code of the last window that too many wrong codes closed.
    locked: Mutex<Option<String>>,
    hits: Mutex<HashMap<IpAddr, VecDeque<Instant>>>,
    ttl: Duration,
}

fn random_code() -> String {
    let mut rng = StdRng::from_os_rng();
    (0..CODE_DIGITS)
        .map(|_| char::from(b'0' + rng.random_range(0..10u8)))
        .collect()
}

impl Pairing {
    pub fn new(ttl: Duration) -> Self {
        Self {
            window: Mutex::new(None),
            locked: Mutex::new(None),
            hits: Mutex::new(HashMap::new()),
            ttl,
        }
    }

    /// Opens a window with a fresh code; an earlier window is replaced.
    pub fn open(&self) -> PairingOffer {
        let code = random_code();
        let expires = Instant::now() + self.ttl;
        *self.window.lock().unwrap_or_else(|e| e.into_inner()) = Some(Window {
            code: code.clone(),
            expires,
            wrong: 0,
        });
        PairingOffer {
            code,
            valid_for: self.ttl,
            expires,
        }
    }

    pub fn close(&self) {
        *self.window.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    pub fn is_open(&self) -> bool {
        let mut w = self.window.lock().unwrap_or_else(|e| e.into_inner());
        if w.as_ref().is_some_and(|w| w.expires <= Instant::now()) {
            *w = None;
        }
        w.is_some()
    }

    /// Test aid: moves the open window's end.
    pub(crate) fn expire_for_tests(&self, after: Duration) -> Instant {
        let expires = Instant::now() + after;
        if let Some(w) = self
            .window
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
        {
            w.expires = expires;
        }
        expires
    }

    /// Closes the window only if it shows exactly `code`: a newer one is never touched.
    pub fn close_if(&self, code: &str) {
        let mut w = self.window.lock().unwrap_or_else(|e| e.into_inner());
        if w.as_ref()
            .is_some_and(|w| bool::from(w.code.as_bytes().ct_eq(code.as_bytes())))
        {
            *w = None;
        }
    }

    /// The window that showed `code` was closed by too many wrong codes.
    pub fn locked_out(&self, code: &str) -> bool {
        self.locked
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_deref()
            == Some(code)
    }

    /// The open window shows exactly `code`.
    pub fn is_current(&self, code: &str) -> bool {
        self.window
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|w| {
                w.expires > Instant::now() && bool::from(w.code.as_bytes().ct_eq(code.as_bytes()))
            })
    }

    fn rate_limited(&self, ip: IpAddr) -> bool {
        let now = Instant::now();
        let mut hits = self.hits.lock().unwrap_or_else(|e| e.into_inner());
        if hits.len() > 1024 {
            hits.retain(|_, q| {
                q.back()
                    .is_some_and(|t| now.duration_since(*t) < Duration::from_secs(60))
            });
        }
        let q = hits.entry(ip).or_default();
        while q
            .front()
            .is_some_and(|t| now.duration_since(*t) >= Duration::from_secs(60))
        {
            q.pop_front();
        }
        if q.len() >= PAIR_RATE_PER_MIN {
            return true;
        }
        q.push_back(now);
        false
    }

    /// Checks a code. A correct code consumes the window (single use); the fifth wrong code
    /// closes it.
    pub fn attempt(&self, ip: IpAddr, code: &str) -> Attempt {
        if self.rate_limited(ip) {
            return Attempt::RateLimited;
        }
        let mut guard = self.window.lock().unwrap_or_else(|e| e.into_inner());
        let Some(w) = guard.as_mut() else {
            return Attempt::Closed;
        };
        if w.expires <= Instant::now() {
            *guard = None;
            return Attempt::Expired;
        }
        let ok = bool::from(w.code.as_bytes().ct_eq(code.as_bytes()));
        if ok {
            *guard = None;
            return Attempt::Accepted;
        }
        w.wrong += 1;
        if w.wrong >= MAX_WRONG_CODES {
            // Under the window lock: whoever sees the window gone also sees why.
            *self.locked.lock().unwrap_or_else(|e| e.into_inner()) = guard.take().map(|w| w.code);
        }
        Attempt::Wrong
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(n: u8) -> IpAddr {
        IpAddr::from([192, 168, 1, n])
    }

    #[test]
    fn the_offer_expires_at_the_window_s_own_instant() {
        let p = Pairing::new(Duration::from_secs(60));
        let offer = p.open();
        let window = p.window.lock().unwrap();
        assert_eq!(window.as_ref().map(|w| w.expires), Some(offer.expires));
    }

    #[test]
    fn closing_by_code_never_touches_a_newer_window() {
        let p = Pairing::new(Duration::from_secs(60));
        let old = p.open();
        let new = p.open();
        p.close_if(&old.code);
        assert!(p.is_current(&new.code));
        p.close_if(&new.code);
        assert!(!p.is_open() && !p.locked_out(&new.code));
    }

    #[test]
    fn a_window_closed_by_wrong_codes_says_so() {
        let p = Pairing::new(Duration::from_secs(60));
        let offer = p.open();
        for n in 0..MAX_WRONG_CODES {
            assert!(!p.locked_out(&offer.code));
            p.attempt(ip(n as u8), "x");
        }
        assert!(!p.is_open() && p.locked_out(&offer.code));
        assert!(!p.locked_out(&p.open().code));
    }

    #[test]
    fn code_is_eight_digits_and_single_use() {
        let p = Pairing::new(Duration::from_secs(60));
        assert_eq!(p.attempt(ip(1), "00000000"), Attempt::Closed);
        let offer = p.open();
        assert_eq!(offer.code.len(), CODE_DIGITS);
        assert!(offer.code.bytes().all(|b| b.is_ascii_digit()));
        assert_eq!(p.attempt(ip(1), &offer.code), Attempt::Accepted);
        assert_eq!(p.attempt(ip(1), &offer.code), Attempt::Closed);
    }

    #[test]
    fn five_wrong_codes_close_the_window() {
        let p = Pairing::new(Duration::from_secs(60));
        let offer = p.open();
        let wrong = if offer.code == "11111111" {
            "22222222"
        } else {
            "11111111"
        };
        for _ in 0..MAX_WRONG_CODES {
            assert_eq!(p.attempt(ip(2), wrong), Attempt::Wrong);
        }
        // Even the right code no longer works.
        assert_eq!(p.attempt(ip(2), &offer.code), Attempt::Closed);
        assert!(!p.is_open());
    }

    #[test]
    fn expired_window_refuses() {
        let p = Pairing::new(Duration::from_millis(30));
        let offer = p.open();
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(p.attempt(ip(3), &offer.code), Attempt::Expired);
        assert_eq!(p.attempt(ip(3), &offer.code), Attempt::Closed);
    }

    #[test]
    fn requests_are_rate_limited_per_ip() {
        let p = Pairing::new(Duration::from_secs(60));
        for _ in 0..PAIR_RATE_PER_MIN {
            assert_eq!(p.attempt(ip(4), "x"), Attempt::Closed);
        }
        assert_eq!(p.attempt(ip(4), "x"), Attempt::RateLimited);
        assert_eq!(p.attempt(ip(5), "x"), Attempt::Closed);
    }

    #[test]
    fn channel_approver_times_out_and_answers() {
        let (a, _rx) = ChannelApprover::new(Duration::from_millis(50));
        let info = PairApproval {
            label: "T".into(),
            peer: ip(6),
            replaces: None,
        };
        assert!(!a.approve(&info));
        let (a, rx) = ChannelApprover::new(Duration::from_secs(5));
        let h = std::thread::spawn(move || rx.recv().unwrap().respond(true));
        assert!(a.approve(&info));
        h.join().unwrap();
    }
}
