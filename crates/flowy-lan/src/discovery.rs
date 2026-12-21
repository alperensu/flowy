//! Finding a host again after its address changed (S1).
//!
//! The host announces itself with a tiny UDP datagram (`{v, host_id, port}`, at most 512 bytes)
//! to the directed broadcast address of the network it shares on, every few seconds, but only
//! while at least one device is paired. A directed broadcast needs no multicast group, no
//! per-interface join and no extra permission on the host (the simpler of the two safe options);
//! the receiver binds one UDP port and listens only while a paired host is unreachable.
//!
//! An announcement is a hint, never a fact. The receiver acts only on datagrams from a private
//! IPv4 source about a host it is paired with, tries each candidate at most once a minute, keeps
//! the candidate set and the global verification rate bounded, verifies one candidate at a time
//! over pinned TLS with `GET /v2/hello`, and writes the new address only when the certificate
//! fingerprint and the `host_id` both match.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use flowy_store::Store;

use crate::interfaces::private_interfaces;
use crate::receiver::LanReceiver;
use crate::wire::{Announce, MAX_UDP_ANNOUNCE, UDP_ANNOUNCE_PORT, is_private_lan_ipv4};

/// How often a host announces.
pub const ANNOUNCE_EVERY: Duration = Duration::from_secs(5);
/// Candidates remembered by the rate limiter.
pub const MAX_CANDIDATES: usize = 32;
/// The same candidate is verified at most this often.
pub const CANDIDATE_EVERY: Duration = Duration::from_secs(60);
/// Verifications of any candidate are at least this far apart.
pub const VERIFY_EVERY: Duration = Duration::from_secs(2);

fn sleep_unless(stop: &AtomicBool, total: Duration) {
    let end = Instant::now() + total;
    while Instant::now() < end && !stop.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Starts the host's announcer. `None` for loopback or a non-private address. The thread ends
/// when `stop` is set.
pub(crate) fn spawn_announcer(
    store: Store,
    host_id: String,
    bind: Ipv4Addr,
    port: u16,
    stop: Arc<AtomicBool>,
) -> Option<std::thread::JoinHandle<()>> {
    if !is_private_lan_ipv4(bind) {
        return None;
    }
    let broadcast = private_interfaces()
        .into_iter()
        .find(|i| i.address == bind)
        .map(|i| i.broadcast)?;
    let socket = UdpSocket::bind((bind, 0)).ok()?;
    socket.set_broadcast(true).ok()?;
    let datagram = serde_json::to_vec(&Announce {
        v: 1,
        host_id,
        port,
    })
    .ok()?;
    debug_assert!(datagram.len() <= MAX_UDP_ANNOUNCE);
    std::thread::Builder::new()
        .name("flowy-lan-announce".into())
        .spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                // Nothing is announced while no device is paired.
                let paired = store
                    .lan_devices()
                    .map(|d| d.iter().any(|d| d.state == flowy_store::DEVICE_ACTIVE))
                    .unwrap_or(false);
                if paired {
                    let _ = socket.send_to(&datagram, (broadcast, UDP_ANNOUNCE_PORT));
                }
                sleep_unless(&stop, ANNOUNCE_EVERY);
            }
        })
        .ok()
}

/// A datagram worth looking at: well-formed, small, from a private LAN source (loopback only
/// when allowed). Returns `(host_id, ip, port)`.
pub fn parse_announce(
    datagram: &[u8],
    src: IpAddr,
    allow_loopback: bool,
) -> Option<(String, Ipv4Addr, u16)> {
    if datagram.len() > MAX_UDP_ANNOUNCE {
        return None;
    }
    let IpAddr::V4(ip) = src else {
        return None;
    };
    if !(is_private_lan_ipv4(ip) || (allow_loopback && ip.is_loopback())) {
        return None;
    }
    let a: Announce = serde_json::from_slice(datagram).ok()?;
    (a.v == 1 && a.port != 0 && flowy_store::is_uuid_like(&a.host_id))
        .then_some((a.host_id, ip, a.port))
}

/// Bounds the verification work an unauthenticated datagram can cause.
#[derive(Default)]
pub struct VerifyGate {
    seen: HashMap<(Ipv4Addr, u16), Instant>,
    last: Option<Instant>,
}

impl VerifyGate {
    /// True when `candidate` may be verified now; records it.
    pub fn admit(&mut self, candidate: (Ipv4Addr, u16), now: Instant) -> bool {
        if self
            .last
            .is_some_and(|t| now.saturating_duration_since(t) < VERIFY_EVERY)
        {
            return false;
        }
        if self
            .seen
            .get(&candidate)
            .is_some_and(|t| now.saturating_duration_since(*t) < CANDIDATE_EVERY)
        {
            return false;
        }
        self.seen
            .retain(|_, t| now.saturating_duration_since(*t) < CANDIDATE_EVERY);
        while self.seen.len() >= MAX_CANDIDATES {
            let Some(oldest) = self.seen.iter().min_by_key(|(_, t)| **t).map(|(k, _)| *k) else {
                break;
            };
            self.seen.remove(&oldest);
        }
        self.seen.insert(candidate, now);
        self.last = Some(now);
        true
    }
}

/// The receiver's listener. Dropping or stopping it closes the socket.
pub struct Discovery {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    port: u16,
}

impl Discovery {
    /// Listens on `bind:port` (`0.0.0.0:UDP_ANNOUNCE_PORT` in the product). `on_changed(host_id)`
    /// is called after a host's address was verified and replaced.
    pub fn start(
        receiver: Arc<LanReceiver>,
        bind: Ipv4Addr,
        port: u16,
        allow_loopback: bool,
        on_changed: Arc<dyn Fn(&str) + Send + Sync>,
    ) -> std::io::Result<Self> {
        let socket = UdpSocket::bind(SocketAddr::from((bind, port)))?;
        socket.set_read_timeout(Some(Duration::from_millis(500)))?;
        let port = socket.local_addr()?.port();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let thread = std::thread::Builder::new()
            .name("flowy-lan-discovery".into())
            .spawn(move || {
                let mut gate = VerifyGate::default();
                let mut buf = [0u8; MAX_UDP_ANNOUNCE + 1];
                while !flag.load(Ordering::SeqCst) {
                    let Ok((n, src)) = socket.recv_from(&mut buf) else {
                        continue;
                    };
                    let Some((host_id, ip, port)) =
                        parse_announce(&buf[..n], src.ip(), allow_loopback)
                    else {
                        continue;
                    };
                    let known = receiver
                        .hosts()
                        .unwrap_or_default()
                        .into_iter()
                        .find(|h| h.host_id == host_id);
                    let Some(host) = known else { continue };
                    if host.address == ip.to_string() && host.port == port {
                        continue;
                    }
                    if !gate.admit((ip, port), Instant::now()) {
                        continue;
                    }
                    if matches!(
                        receiver.verify_and_set_endpoint(&host_id, IpAddr::V4(ip), port),
                        Ok(true)
                    ) {
                        on_changed(&host_id);
                    }
                }
            })?;
        Ok(Self {
            stop,
            thread: Some(thread),
            port,
        })
    }

    /// The UDP port actually bound.
    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn stop(mut self) {
        self.close();
    }

    fn close(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Discovery {
    fn drop(&mut self) {
        self.close();
    }
}

/// The UDP port the product listens on.
pub const LISTEN_PORT: u16 = UDP_ANNOUNCE_PORT;

#[cfg(test)]
mod tests {
    use super::*;

    const HOST: &str = "11111111-1111-4111-8111-111111111111";

    fn ann(v: u32, host: &str, port: u16) -> Vec<u8> {
        serde_json::to_vec(&Announce {
            v,
            host_id: host.into(),
            port,
        })
        .unwrap()
    }

    #[test]
    fn only_small_private_wellformed_announcements_pass() {
        let lan: IpAddr = "192.168.1.9".parse().unwrap();
        assert_eq!(
            parse_announce(&ann(1, HOST, 5000), lan, false),
            Some((HOST.to_string(), "192.168.1.9".parse().unwrap(), 5000))
        );
        let public: IpAddr = "8.8.8.8".parse().unwrap();
        let lo: IpAddr = "127.0.0.1".parse().unwrap();
        assert!(parse_announce(&ann(1, HOST, 5000), public, false).is_none());
        assert!(parse_announce(&ann(1, HOST, 5000), lo, false).is_none());
        assert!(parse_announce(&ann(1, HOST, 5000), lo, true).is_some());
        assert!(parse_announce(&ann(2, HOST, 5000), lan, false).is_none());
        assert!(parse_announce(&ann(1, HOST, 0), lan, false).is_none());
        assert!(parse_announce(&ann(1, "../x", 5000), lan, false).is_none());
        assert!(parse_announce(b"not json", lan, false).is_none());
        let mut big = ann(1, HOST, 5000);
        big.extend(std::iter::repeat_n(b' ', MAX_UDP_ANNOUNCE));
        assert!(parse_announce(&big, lan, false).is_none());
        let v6: IpAddr = "fe80::1".parse().unwrap();
        assert!(parse_announce(&ann(1, HOST, 5000), v6, false).is_none());
    }

    #[test]
    fn the_gate_bounds_rate_and_candidate_set() {
        let mut g = VerifyGate::default();
        let t = Instant::now();
        let c = |i: u8| (Ipv4Addr::new(192, 168, 1, i), 5000u16);
        assert!(g.admit(c(1), t));
        assert!(!g.admit(c(2), t + Duration::from_millis(500)));
        assert!(g.admit(c(2), t + Duration::from_secs(3)));
        assert!(!g.admit(c(1), t + Duration::from_secs(10)));
        assert!(g.admit(c(1), t + Duration::from_secs(70)));
        let mut now = t + Duration::from_secs(100);
        for i in 0..200u8 {
            now += VERIFY_EVERY;
            g.admit(c(i), now);
            assert!(g.seen.len() <= MAX_CANDIDATES);
        }
    }
}
