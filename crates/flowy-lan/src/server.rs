//! The host: an HTTPS server inside Flowy that exposes the published library to paired devices.
//!
//! Off until [`LanHost::start`]; binds only the chosen private IPv4 address; closes the socket
//! on [`LanHost::stop`]. Every request except pairing needs a device token. Files are opened
//! only through `flowy-local`'s safe opener, by opaque track id.

use std::collections::HashMap;
use std::convert::Infallible;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context as _, bail};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bytes::Bytes;
use flowy_local::{LocalError, LocalLibrary};
use flowy_store::{
    LanDevice, LibraryEditSummary, LocalTrackRecord, OpEnv, OpsError, OpsRequest, Store,
    SyncRefused, is_uuid_like, media_rev,
};
use http_body_util::{BodyExt, Limited};
use hyper::body::Incoming;
use hyper::header::{self, HeaderMap, HeaderValue};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use rand::RngCore;
use rand::SeedableRng;
use rand::rngs::StdRng;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::net::TcpListener;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, mpsc, watch};
use tokio_rustls::TlsAcceptor;

use crate::account::{AccountErr, AccountQuery, account_page};
use crate::handoff::caps_have_handoff;
use crate::hub::{Begin, LiveHub, QueueError, RateKind};
use crate::pairing::{Attempt, PairApproval, PairApprover, Pairing, PairingOffer};
use crate::remote::{RemoteExec, RemoteHandler};
use crate::stream::{HostBody, TimedIo, pump_reader};
use crate::tls::HostIdentity;
use crate::wire::{
    CAP_HANDOFF, CAP_LIBRARY_LIKES_IMPORT, CAP_LIBRARY_OPS, CAP_LIBRARY_PLAYLISTS,
    CAP_SYNC_RECORDS, CAPS_HEADER, CLIENT_ID_HEADER, CatalogPage, CatalogRow, CmdOutcome,
    DEFAULT_COMMAND_TTL_MS, DEFAULT_PAGE, ErrorBody, EventsResponse, FROM_HOST, HandoffPayload,
    HandoffRequestIn, HelloLimits, HelloPerms, HelloResponse, LanRemoteOp, LiveEvent,
    MAX_ACCOUNT_PLAYLISTS, MAX_CONNECTIONS, MAX_CONNECTIONS_PER_IP, MAX_COVER_BYTES,
    MAX_EVENTS_BYTES, MAX_HANDOFF_BODY, MAX_HEADER_BYTES, MAX_LONG_POLLS, MAX_OPS_BODY,
    MAX_OPS_PER_BATCH, MAX_PAGE, MAX_PAIR_BODY, MAX_PRESENCE_BYTES, MAX_REMOTE_BODY, MAX_STREAMS,
    MAX_STREAMS_PER_DEVICE, MAX_SYNC_BODY, MAX_SYNC_EVENTS, MAX_SYNC_RECORDS, MAX_WAIT_SECS,
    OpsRequestBody, OpsResponseBody, PAIR_WINDOW_SECS, PROTO_V2, PairRequest, PairResponse,
    PairingString, PresenceReport, RemoteReply, RemoteRequestIn, SyncRequest, TARGET_HOST,
    audio_mime, clean_label, is_private_lan_ipv4,
};

/// What the application does when a paired phone changed the library (the host has already
/// committed the change). Called on a host worker thread, never with a store lock held.
pub trait LibraryEditHandler: Send + Sync + 'static {
    fn on_library_edit(&self, summary: &LibraryEditSummary);
}

/// Called (on a host worker thread) with the device id whenever a device's presence changed.
pub type PresenceCallback = Arc<dyn Fn(&str) + Send + Sync>;

/// How often the library watcher looks at the store, and how long a burst of writes may
/// settle before the catalog revision is recomputed.
const WATCH_EVERY: Duration = Duration::from_secs(1);
const WATCH_DEBOUNCE: Duration = Duration::from_millis(500);
/// A sync round is over when its device was quiet this long; a long one is told this often.
const SYNC_QUIET: Duration = Duration::from_millis(1200);
const SYNC_TELL_EVERY: Duration = Duration::from_secs(5);
/// A device that polled this recently is reachable for a command.
const ONLINE_WITHIN: Duration = Duration::from_secs(45);
/// The watcher only works while some device polled this recently.
const WATCH_WHILE_POLLED: Duration = Duration::from_secs(60);

/// How long after sending a handoff the device's answer is still taken (the sender waits less).
const HANDOFF_ANSWER_WINDOW: Duration = Duration::from_secs(12);

/// A handoff the host queued for a device: what a later cancel or answer is bound to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffTicket {
    pub device_id: String,
    pub session: String,
    pub n: u64,
    /// The one absolute moment the answer must have arrived by: the answer slot closes at it and
    /// the sender stops waiting at it. An answer that comes later is never taken, even if the
    /// sender's worker wakes up after it.
    pub deadline: Instant,
}

/// Why the host could not queue a command for a device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SendError {
    #[error("cihazın çalmayı yönetme izni kapalı")]
    Denied,
    #[error("cihaz şu an bağlı değil")]
    Offline,
    #[error("cihazın komut kuyruğu dolu")]
    Busy,
    #[error("cihaz çalma devrini desteklemiyor")]
    Unsupported,
    #[error("devredilecek sıra geçersiz")]
    Invalid,
    /// The handoff may no longer leave (its sender's private session started).
    #[error("devir geri çekildi")]
    Withdrawn,
}

/// A device's last presence as the host holds it.
#[derive(Debug, Clone, PartialEq)]
pub struct DevicePresence {
    pub report: PresenceReport,
    pub age: Duration,
}

/// Host tuning. The defaults are the product values; tests shorten the timers.
#[derive(Debug, Clone)]
pub struct HostConfig {
    /// Allow binding 127.0.0.1 (tests only; the app leaves this off).
    pub allow_loopback: bool,
    /// Pairing code lifetime.
    pub pair_window: Duration,
    /// How long the owner has to approve a device.
    pub approve_timeout: Duration,
    /// How long a computed catalog revision is reused for paged requests. The first page of a
    /// catalog request always recomputes.
    pub revision_recheck: Duration,
    /// A media response that makes no progress for this long is dropped.
    pub stall_timeout: Duration,
    /// Test hook: pause between opening a file and admitting the stream (the window a
    /// revoke must not slip through). Zero in the product.
    #[doc(hidden)]
    pub admit_delay: Duration,
}

impl Default for HostConfig {
    fn default() -> Self {
        Self {
            allow_loopback: false,
            pair_window: Duration::from_secs(PAIR_WINDOW_SECS),
            approve_timeout: Duration::from_secs(60),
            revision_recheck: Duration::from_secs(2),
            stall_timeout: Duration::from_secs(30),
            admit_delay: Duration::ZERO,
        }
    }
}

struct Shared {
    store: Store,
    library: LocalLibrary,
    host_id: String,
    cfg: HostConfig,
    approver: Arc<dyn PairApprover>,
    pairing: Pairing,
    /// Serializes "is this device still allowed" with "register the stream" and with revoke.
    gate: Mutex<()>,
    /// Tracks whose live file no longer matches the catalog and were already announced.
    stale_marked: Mutex<std::collections::HashSet<String>>,
    /// Per-device cut-off flags of live streams; set on revoke.
    cancel: Mutex<HashMap<String, Arc<AtomicBool>>>,
    stream_counts: Mutex<HashMap<String, usize>>,
    media_slots: Arc<Semaphore>,
    revision: Mutex<Option<(Instant, i64)>>,
    /// Bumped (under the gate) whenever the publish scope changes; catalog and cover bodies
    /// carry the value they were checked against and fail once it moves.
    scope_epoch: Arc<AtomicU64>,
    /// Set on stop: every live stream ends.
    stopped: Mutex<Arc<AtomicBool>>,
    /// Live events, presences and replay windows (S1).
    hub: LiveHub,
    /// Bumped after the store write (under the gate) whenever a device's permission changes or
    /// the host stops; a command that sees it move re-reads the permission before it runs.
    perm_epoch: Arc<AtomicU64>,
    /// Devices with a long poll open (the rest of the connection pool stays free for media):
    /// a device holds at most one slot however many polls it opens (a newer poll replaces the
    /// older one), and only `MAX_LONG_POLLS` devices can poll at once.
    lp_active: Mutex<HashMap<String, usize>>,
    /// Request bodies being read, per device (a slow sender cannot hold the pool).
    body_active: Mutex<HashMap<String, usize>>,
    handler: Mutex<Option<Arc<dyn RemoteHandler>>>,
    /// The one long-lived connection every account write goes through (a second connection to
    /// the same file; the main store itself for in-memory databases). Account writes never open
    /// a connection per request.
    write_store: Store,
    /// The library stamp the host last accounted for in `library_seq`. Held while a batch is
    /// applied: whoever looks at the library waits for the batch and its new stamp.
    last_stamp: Mutex<Option<u64>>,
    edit_handler: Mutex<Option<Arc<dyn LibraryEditHandler>>>,
    /// Test aid: answers like a version without `/v2`.
    no_v2: AtomicBool,
    /// Record sync edits the desktop was not told about yet, by device ([`note_sync`]).
    sync_edits: Mutex<HashMap<String, SyncEdits>>,
    on_presence: Mutex<Option<PresenceCallback>>,
    /// Wakes the library watcher at once.
    kick: Notify,
    /// Session id and counter of the commands the host itself sends to devices.
    cmd_session: String,
    cmd_seq: AtomicU64,
}

struct Running {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    shutdown: watch::Sender<bool>,
    thread: std::thread::JoinHandle<()>,
    announcer: Option<std::thread::JoinHandle<()>>,
}

/// The LAN host. Cheap to share behind an `Arc`.
pub struct LanHost {
    shared: Arc<Shared>,
    data_dir: PathBuf,
    /// Only held for a look or a swap, never across disk, SQLite or thread work: the interface
    /// thread reads the listener's state through it.
    run: Mutex<Option<Running>>,
    /// Serializes `start`, `stop` and `shutdown` (lock order: `start_lock` → `run`).
    start_lock: Mutex<()>,
    /// Test aid: runs inside `start`, after the socket is bound and before it is published.
    start_pause: Mutex<Option<StartPause>>,
    /// Test aid: the next `stop` cannot save "off".
    fail_off_save: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

type StartPause = Arc<dyn Fn() + Send + Sync>;

/// What the listener is doing, read in one go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Listener {
    Running(SocketAddr),
    /// The thread ended on its own (see [`LanHost::died_at`]).
    Died(SocketAddr),
    Stopped,
}

impl LanHost {
    /// Creates the host object. Nothing is bound and no certificate is made until `start`.
    pub fn new(
        store: Store,
        library: LocalLibrary,
        data_dir: impl Into<PathBuf>,
        approver: Arc<dyn PairApprover>,
        cfg: HostConfig,
    ) -> anyhow::Result<Self> {
        let state = store.lan_host_state(&uuid::Uuid::new_v4().to_string())?;
        let write_store = store.reopen().unwrap_or_else(|| store.clone());
        Ok(Self {
            shared: Arc::new(Shared {
                pairing: Pairing::new(cfg.pair_window),
                store,
                library,
                host_id: state.host_id,
                cfg,
                approver,
                gate: Mutex::new(()),
                stale_marked: Mutex::default(),
                cancel: Mutex::default(),
                stream_counts: Mutex::default(),
                media_slots: Arc::new(Semaphore::new(MAX_STREAMS)),
                revision: Mutex::default(),
                scope_epoch: Arc::new(AtomicU64::new(0)),
                stopped: Mutex::new(Arc::new(AtomicBool::new(false))),
                hub: LiveHub::new(),
                perm_epoch: Arc::new(AtomicU64::new(0)),
                lp_active: Mutex::default(),
                body_active: Mutex::default(),
                handler: Mutex::new(None),
                write_store,
                last_stamp: Mutex::new(None),
                edit_handler: Mutex::new(None),
                no_v2: AtomicBool::new(false),
                sync_edits: Mutex::default(),
                on_presence: Mutex::new(None),
                kick: Notify::new(),
                cmd_session: uuid::Uuid::new_v4().to_string(),
                cmd_seq: AtomicU64::new(0),
            }),
            data_dir: data_dir.into(),
            run: Mutex::new(None),
            start_lock: Mutex::new(()),
            start_pause: Mutex::new(None),
            fail_off_save: Mutex::new(None),
        })
    }

    pub fn host_id(&self) -> &str {
        &self.shared.host_id
    }

    fn run(&self) -> std::sync::MutexGuard<'_, Option<Running>> {
        self.run.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn start_lock(&self) -> std::sync::MutexGuard<'_, ()> {
        self.start_lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Test aid: every `/v2` route is unknown, as on an old version.
    #[doc(hidden)]
    pub fn refuse_v2_for_tests(&self, on: bool) {
        self.shared.no_v2.store(on, Ordering::SeqCst);
    }

    /// Test aid: `pause` runs in the middle of every later `start` (slow disk or database).
    #[doc(hidden)]
    pub fn pause_start_for_tests(&self, pause: impl Fn() + Send + Sync + 'static) {
        *self.start_pause.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(pause));
    }

    pub fn listener(&self) -> Listener {
        match self.run().as_ref() {
            Some(r) if r.thread.is_finished() => Listener::Died(r.addr),
            Some(r) => Listener::Running(r.addr),
            None => Listener::Stopped,
        }
    }

    /// The listener thread is alive (a thread that ended on its own is not "running").
    pub fn is_running(&self) -> bool {
        self.local_addr().is_some()
    }

    /// The bound address while running.
    pub fn local_addr(&self) -> Option<SocketAddr> {
        match self.listener() {
            Listener::Running(addr) => Some(addr),
            _ => None,
        }
    }

    /// The address the listener was serving when its thread ended without [`LanHost::stop`] or
    /// [`LanHost::shutdown`] (a panic, or a runtime that could not start). `None` otherwise.
    pub fn died_at(&self) -> Option<SocketAddr> {
        match self.listener() {
            Listener::Died(addr) => Some(addr),
            _ => None,
        }
    }

    /// Test aid: `n` wrong codes against the open window, as a peer would send them.
    #[doc(hidden)]
    pub fn wrong_codes_for_tests(&self, n: u8) {
        for i in 0..n {
            let ip = IpAddr::from([192, 0, 2, i]);
            self.shared.pairing.attempt(ip, "yanlış");
        }
    }

    /// Test aid: the open window now closes `after` from now; returns that instant.
    #[doc(hidden)]
    pub fn expire_pairing_for_tests(&self, after: Duration) -> Instant {
        self.shared.pairing.expire_for_tests(after)
    }

    /// Test aid: ends the listener thread the way a crash would, without telling the host.
    #[doc(hidden)]
    pub fn end_listener_for_tests(&self) {
        if let Some(r) = self.run().as_ref() {
            let _ = r.shutdown.send(true);
            while !r.thread.is_finished() {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }

    /// Fingerprint of the host certificate (creates the identity files on first use).
    pub fn fingerprint(&self) -> anyhow::Result<String> {
        Ok(HostIdentity::load_or_create(&self.data_dir)?
            .fingerprint()
            .to_string())
    }

    /// Binds `bind` (a private IPv4 address; loopback only when the config allows it) and
    /// starts serving. `port` `None` uses the persisted port (0 = let the OS pick); the port
    /// actually bound is persisted. Marks the host enabled in the store.
    pub fn start(&self, bind: Ipv4Addr, port: Option<u16>) -> anyhow::Result<SocketAddr> {
        let allowed =
            is_private_lan_ipv4(bind) || (self.shared.cfg.allow_loopback && bind.is_loopback());
        if !allowed {
            bail!("yalnız yerel ağ (özel) IPv4 adresleri kullanılabilir");
        }
        let _one = self.start_lock();
        if self.died_at().is_some() {
            // Clears what the dead listener left behind (its announcer, the pairing window).
            self.shutdown_locked();
        }
        if self.run().is_some() {
            bail!("LAN sunucusu zaten çalışıyor");
        }
        let identity = HostIdentity::load_or_create(&self.data_dir)?;
        let tls = identity.server_config()?;
        let persisted = self.shared.store.lan_host_state(&self.shared.host_id)?.port;
        let want = port.unwrap_or(persisted);
        let listener = match std::net::TcpListener::bind((bind, want)) {
            Ok(l) => l,
            // The remembered port is taken by something else: let the OS pick another.
            Err(_) if want != 0 && port.is_none() => std::net::TcpListener::bind((bind, 0))
                .context("LAN sunucusu için bağlantı noktası açılamadı")?,
            Err(e) => return Err(e).context("LAN sunucusu için bağlantı noktası açılamadı"),
        };
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;
        self.shared
            .store
            .lan_set_host_endpoint(&bind.to_string(), addr.port())?;
        self.shared.store.lan_set_host_enabled(true)?;

        let stop = Arc::new(AtomicBool::new(false));
        *self
            .shared
            .stopped
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = stop.clone();
        let (shutdown, shutdown_rx) = watch::channel(false);
        let shared = self.shared.clone();
        let thread = std::thread::Builder::new()
            .name("flowy-lan-host".into())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(_) => return,
                };
                rt.block_on(serve(shared, listener, tls, shutdown_rx));
                rt.shutdown_timeout(Duration::from_secs(2));
            })
            .context("LAN sunucu iş parçacığı başlatılamadı")?;
        let announcer = crate::discovery::spawn_announcer(
            self.shared.store.clone(),
            self.shared.host_id.clone(),
            bind,
            addr.port(),
            stop.clone(),
        );
        let pause = self
            .start_pause
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(pause) = pause {
            pause();
        }
        *self.run() = Some(Running {
            addr,
            stop,
            shutdown,
            thread,
            announcer,
        });
        Ok(addr)
    }

    /// Closes the socket, ends every live stream and closes the pairing window. The enabled
    /// flag in the store is cleared too (a deliberate stop). Use [`LanHost::shutdown`] to stop
    /// on app exit while keeping the setting.
    /// An error means the listener is closed but "off" could not be saved.
    pub fn stop(&self) -> anyhow::Result<()> {
        let _one = self.start_lock();
        self.shutdown_locked();
        let fail = self
            .fail_off_save
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(during) = fail {
            during();
            bail!("LAN paylaşımı ayarı kaydedilemedi (deneme)");
        }
        self.shared.store.lan_set_host_enabled(false)
    }

    /// Test aid: the next [`LanHost::stop`] closes the listener, runs `during` and fails to
    /// save.
    #[doc(hidden)]
    pub fn fail_next_off_save_for_tests(&self, during: impl FnOnce() + Send + 'static) {
        *self.fail_off_save.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(during));
    }

    /// Like [`LanHost::stop`] but leaves the persisted enabled flag (app exit).
    pub fn shutdown(&self) {
        let _one = self.start_lock();
        self.shutdown_locked();
    }

    fn shutdown_locked(&self) {
        let running = self.run().take();
        self.shared.pairing.close();
        if let Some(r) = running {
            {
                // Under the gate: a pairing that registers its device either did so before
                // this (and the session is over right after) or sees the stop flag.
                let _gate = self.shared.gate.lock().unwrap_or_else(|e| e.into_inner());
                r.stop.store(true, Ordering::SeqCst);
                self.shared.perm_epoch.fetch_add(1, Ordering::SeqCst);
            }
            let _ = r.shutdown.send(true);
            self.shared.hub.notify.notify_waiters();
            let _ = r.thread.join();
            if let Some(a) = r.announcer {
                let _ = a.join();
            }
        }
        // The tasks that would have told about these ended with the runtime.
        let waiting: Vec<SyncEdits> = self
            .shared
            .sync_edits
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain()
            .map(|(_, e)| e)
            .collect();
        if !waiting.is_empty() {
            let shared = self.shared.clone();
            let _ = std::thread::Builder::new()
                .name("flowy-lan-edits".into())
                .spawn(move || {
                    for e in waiting {
                        tell_sync(&shared, &e.summary);
                    }
                });
        }
    }

    /// Opens a pairing window and returns the code and, when running, the string to show
    /// (or encode as a QR).
    pub fn open_pairing(&self) -> anyhow::Result<(PairingOffer, String)> {
        let Some(addr) = self.local_addr() else {
            bail!("LAN sunucusu çalışmıyor");
        };
        let IpAddr::V4(ip) = addr.ip() else {
            bail!("yalnız IPv4 desteklenir");
        };
        let fingerprint = self.fingerprint()?;
        let offer = self.shared.pairing.open();
        let s = PairingString {
            address: ip,
            port: addr.port(),
            host_id: self.shared.host_id.clone(),
            fingerprint,
            code: offer.code.clone(),
        }
        .format();
        Ok((offer, s))
    }

    pub fn close_pairing(&self) {
        self.shared.pairing.close();
    }

    /// Closes the pairing window only if it still shows `code`.
    pub fn close_pairing_if(&self, code: &str) {
        self.shared.pairing.close_if(code);
    }

    /// The window that showed `code` was closed by too many wrong codes.
    pub fn pairing_locked_out(&self, code: &str) -> bool {
        self.shared.pairing.locked_out(code)
    }

    pub fn pairing_open(&self) -> bool {
        self.shared.pairing.is_open()
    }

    /// `code` belongs to the window that is open now (not an earlier, closed or replaced one).
    pub fn pairing_current(&self, code: &str) -> bool {
        self.shared.pairing.is_current(code)
    }

    pub fn devices(&self) -> anyhow::Result<Vec<LanDevice>> {
        self.shared.store.lan_devices()
    }

    /// Revokes a device: its token stops working at once and its live streams are cut.
    pub fn revoke_device(&self, device_id: &str) -> anyhow::Result<bool> {
        // Under the gate: a request that is being admitted either registered its stream before
        // this (and is cancelled below) or sees the revoked device afterwards.
        let _gate = self.shared.gate.lock().unwrap_or_else(|e| e.into_inner());
        let done = self.shared.store.lan_revoke_device(device_id)?;
        // After the store write: a command that sees the new epoch re-reads the permission.
        self.shared.perm_epoch.fetch_add(1, Ordering::SeqCst);
        self.shared.hub.drop_device(device_id);
        if let Some(flag) = self
            .shared
            .cancel
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(device_id)
        {
            flag.store(true, Ordering::SeqCst);
        }
        Ok(done)
    }

    /// Forces the next catalog request to recompute the revision (call after the library or
    /// the publish scope changes).
    pub fn invalidate_catalog(&self) {
        // A scope change may be behind this call: bodies already checked against the old
        // scope are cut.
        self.bump_scope();
        *self
            .shared
            .revision
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        self.shared.kick.notify_one();
    }

    fn bump_scope(&self) {
        let _gate = self.shared.gate.lock().unwrap_or_else(|e| e.into_inner());
        self.shared.scope_epoch.fetch_add(1, Ordering::SeqCst);
    }

    /// Publishes or unpublishes a local folder. Catalog and cover responses that were already
    /// checked against the old scope are cut before their first byte.
    pub fn set_root_published(&self, root_id: &str, published: bool) -> anyhow::Result<()> {
        let _gate = self.shared.gate.lock().unwrap_or_else(|e| e.into_inner());
        self.shared
            .store
            .lan_set_root_published(root_id, published)?;
        self.shared.scope_epoch.fetch_add(1, Ordering::SeqCst);
        drop(_gate);
        self.invalidate_revision();
        Ok(())
    }

    /// Publishes or unpublishes a playlist (see [`LanHost::set_root_published`]).
    pub fn set_playlist_published(&self, playlist_id: i64, published: bool) -> anyhow::Result<()> {
        let _gate = self.shared.gate.lock().unwrap_or_else(|e| e.into_inner());
        self.shared
            .store
            .lan_set_playlist_published(playlist_id, published)?;
        self.shared.scope_epoch.fetch_add(1, Ordering::SeqCst);
        drop(_gate);
        self.invalidate_revision();
        Ok(())
    }

    /// Turns sharing of liked tracks on or off (see [`LanHost::set_root_published`]).
    pub fn set_publish_likes(&self, publish: bool) -> anyhow::Result<()> {
        let _gate = self.shared.gate.lock().unwrap_or_else(|e| e.into_inner());
        self.shared.store.lan_set_publish_likes(publish)?;
        self.shared.scope_epoch.fetch_add(1, Ordering::SeqCst);
        drop(_gate);
        self.invalidate_revision();
        Ok(())
    }

    fn invalidate_revision(&self) {
        *self
            .shared
            .revision
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        self.shared.kick.notify_one();
    }

    /// The library changed (a like, a playlist edit, an import): recompute the catalog revision
    /// soon and, if it moved, tell the connected devices. Cheap and never blocks; unlike
    /// [`LanHost::invalidate_catalog`] it does not touch the publish scope, so responses that
    /// are on their way are not cut. The host also notices store writes by itself (the watcher),
    /// so a caller that cannot reach this still gets the hint within a second or two.
    pub fn notify_catalog_changed(&self) {
        self.shared.kick.notify_one();
    }

    /// Turns "may drive playback" on or off for a device. Off: its presence, its queued
    /// commands and its open long poll's player events go at once, and a command that is on
    /// its way finds the permission gone at its execution point.
    pub fn set_device_control(&self, device_id: &str, allow: bool) -> anyhow::Result<bool> {
        let _gate = self.shared.gate.lock().unwrap_or_else(|e| e.into_inner());
        let done = self.shared.store.lan_set_device_control(device_id, allow)?;
        self.shared.perm_epoch.fetch_add(1, Ordering::SeqCst);
        // The device's own epoch moves with every change (on or off): commands queued under the
        // old one never go out, and the device is told the new one.
        self.shared.hub.bump_epoch(device_id);
        if !allow {
            self.shared.hub.drop_control_state(device_id);
        } else {
            self.shared.hub.notify.notify_waiters();
        }
        Ok(done)
    }

    /// Turns "may edit the shared account" on or off for a device. Off: an op batch that is
    /// running stops at its next op (the permission is re-read inside every op's transaction),
    /// and catalog bodies of the account scope that were already computed are cut.
    pub fn set_device_edit(&self, device_id: &str, allow: bool) -> anyhow::Result<bool> {
        let _gate = self.shared.gate.lock().unwrap_or_else(|e| e.into_inner());
        let done = self.shared.store.lan_set_device_edit(device_id, allow)?;
        self.shared.scope_epoch.fetch_add(1, Ordering::SeqCst);
        self.shared.perm_epoch.fetch_add(1, Ordering::SeqCst);
        self.shared.hub.bump_epoch(device_id);
        self.shared.hub.notify.notify_waiters();
        Ok(done)
    }

    /// Turns "may sync history, notes and blocks" on or off for a device. Off: a sync request that
    /// is running finds the permission gone in its own transaction and an answer on its way is cut.
    pub fn set_device_sync(&self, device_id: &str, allow: bool) -> anyhow::Result<bool> {
        let _gate = self.shared.gate.lock().unwrap_or_else(|e| e.into_inner());
        let done = self.shared.store.lan_set_device_sync(device_id, allow)?;
        self.shared.perm_epoch.fetch_add(1, Ordering::SeqCst);
        self.shared.hub.bump_epoch(device_id);
        self.shared.hub.notify.notify_waiters();
        Ok(done)
    }

    /// Installs what the application does after a phone changed the library.
    pub fn set_library_edit_handler(&self, handler: Arc<dyn LibraryEditHandler>) {
        *self
            .shared
            .edit_handler
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(handler);
    }

    /// Installs what runs a remote command on the application's player thread.
    pub fn set_remote_handler(&self, handler: Arc<dyn RemoteHandler>) {
        *self
            .shared
            .handler
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(handler);
    }

    /// Called whenever a device posts a presence.
    pub fn on_presence(&self, cb: PresenceCallback) {
        *self
            .shared
            .on_presence
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(cb);
    }

    /// Publishes what this computer plays to every device that may see it. A private report
    /// is reduced to `{private: true}` here, whatever the caller built.
    pub fn publish_host_presence(&self, report: PresenceReport) {
        self.shared.hub.push_host_presence(report.sanitized());
    }

    /// The last presence a device posted (none after it was revoked or control was turned
    /// off).
    pub fn device_presence(&self, device_id: &str) -> Option<DevicePresence> {
        self.shared
            .hub
            .presence_of(device_id)
            .map(|(report, at)| DevicePresence {
                report,
                age: at.elapsed(),
            })
    }

    /// The device has a long poll open or had one a moment ago.
    pub fn device_online(&self, device_id: &str) -> bool {
        self.shared
            .hub
            .polled_within(device_id, ONLINE_WITHIN, Instant::now())
    }

    /// Asks a device to run a playback command. It is queued for the device's long poll; the
    /// host cannot see the result (the device's next presence shows it). The command is dead
    /// after five seconds.
    pub fn send_command(
        &self,
        device_id: &str,
        op: LanRemoteOp,
        expect_gen: Option<u64>,
    ) -> Result<(), SendError> {
        let _gate = self.shared.gate.lock().unwrap_or_else(|e| e.into_inner());
        match self.shared.store.lan_device_permissions(device_id) {
            Ok(Some((true, true))) => {}
            _ => return Err(SendError::Denied),
        }
        let now = Instant::now();
        if !self.shared.hub.polled_within(device_id, ONLINE_WITHIN, now) {
            return Err(SendError::Offline);
        }
        let n = self.shared.cmd_seq.fetch_add(1, Ordering::SeqCst) + 1;
        self.shared
            .hub
            .push_command(
                device_id,
                &self.shared.cmd_session,
                n,
                now + Duration::from_millis(DEFAULT_COMMAND_TTL_MS),
                expect_gen,
                op,
            )
            .map_err(|e| match e {
                QueueError::Busy => SendError::Busy,
                QueueError::Full => SendError::Offline,
            })
    }

    /// The device said on its last `hello` that it can continue a playback handed to it.
    pub fn device_takes_handoff(&self, device_id: &str) -> bool {
        self.shared.hub.handoff_capable(device_id)
    }

    /// Asks a device to continue this computer's playback ("Bu cihazda devam et"). The same
    /// gates as [`LanHost::send_command`] (device active with control on, online), plus the
    /// device must have announced the handoff capability and the payload must validate. The
    /// device's answer comes through [`LanHost::handoff_result`].
    pub fn send_handoff(
        &self,
        device_id: &str,
        payload: HandoffPayload,
    ) -> Result<HandoffTicket, SendError> {
        self.send_handoff_guarded(device_id, payload, Arc::new(|| true))
    }

    /// [`LanHost::send_handoff`] with a "may it still leave" check: read when it is queued and
    /// at every delivery to the device's long poll; once it says no, a handoff that was not
    /// delivered yet is dropped and never reaches the device. It must be cheap and never block
    /// (it runs under the live hub's lock): an atomic read, typically the sender's
    /// private-session epoch.
    pub fn send_handoff_guarded(
        &self,
        device_id: &str,
        payload: HandoffPayload,
        still_valid: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Result<HandoffTicket, SendError> {
        self.send_handoff_until(device_id, payload, still_valid, HANDOFF_ANSWER_WINDOW)
    }

    /// [`LanHost::send_handoff_guarded`] where the sender waits `wait` for the answer (at most
    /// the answer window). The returned ticket's `deadline` is shared by the answer slot and
    /// the waiter: an answer recorded after it is refused, one recorded before it is handed out
    /// whenever the waiter next looks.
    pub fn send_handoff_until(
        &self,
        device_id: &str,
        payload: HandoffPayload,
        still_valid: Arc<dyn Fn() -> bool + Send + Sync>,
        wait: Duration,
    ) -> Result<HandoffTicket, SendError> {
        let Some(payload) = payload.validated() else {
            return Err(SendError::Invalid);
        };
        let _gate = self.shared.gate.lock().unwrap_or_else(|e| e.into_inner());
        match self.shared.store.lan_device_permissions(device_id) {
            Ok(Some((true, true))) => {}
            _ => return Err(SendError::Denied),
        }
        if !self.shared.hub.handoff_capable(device_id) {
            return Err(SendError::Unsupported);
        }
        let now = Instant::now();
        if !self.shared.hub.polled_within(device_id, ONLINE_WITHIN, now) {
            return Err(SendError::Offline);
        }
        if !still_valid() {
            return Err(SendError::Withdrawn);
        }
        let deadline = now + wait.min(HANDOFF_ANSWER_WINDOW);
        let n = self.shared.cmd_seq.fetch_add(1, Ordering::SeqCst) + 1;
        self.shared
            .hub
            .push_handoff(
                device_id,
                &self.shared.cmd_session,
                n,
                now + Duration::from_millis(DEFAULT_COMMAND_TTL_MS),
                deadline,
                payload,
                still_valid,
            )
            .map_err(|e| match e {
                QueueError::Busy => SendError::Busy,
                QueueError::Full => SendError::Offline,
            })?;
        Ok(HandoffTicket {
            device_id: device_id.to_string(),
            session: self.shared.cmd_session.clone(),
            n,
            deadline,
        })
    }

    /// Withdraws one handoff (by device, session and number) that no long poll of its device
    /// has delivered yet; other handoffs of the device stay. True: it was withdrawn and never
    /// reaches the device. False for one a poll already took (it may be applied there).
    pub fn cancel_handoff(&self, t: &HandoffTicket) -> bool {
        self.shared
            .hub
            .cancel_handoff(&t.device_id, &t.session, t.n)
    }

    /// What the device answered for this handoff (its real result at the device's execution
    /// point), once. `None` while it has not answered, and for good once the device's control
    /// permission changed since the handoff was sent or its answer window closed.
    pub fn handoff_result(&self, t: &HandoffTicket) -> Option<CmdOutcome> {
        if t.session != self.shared.cmd_session {
            return None;
        }
        self.shared
            .hub
            .take_handoff_result(&t.device_id, &t.session, t.n, Instant::now())
    }

    /// The sender stopped waiting for this handoff's answer.
    pub fn forget_handoff(&self, t: &HandoffTicket) {
        self.shared.hub.forget_handoff(&t.device_id, t.n);
    }

    /// The current catalog revision (recomputed now).
    pub fn catalog_revision(&self) -> anyhow::Result<i64> {
        current_revision(&self.shared, true)
    }
}

impl Drop for LanHost {
    fn drop(&mut self) {
        self.shutdown();
    }
}

// ---------------------------------------------------------------------------------------------
// Response plumbing

type Resp = Response<HostBody>;

struct ApiErr {
    status: StatusCode,
    code: &'static str,
    revision: Option<i64>,
}

fn internal_err<E>(_: E) -> ApiErr {
    ApiErr::new(StatusCode::INTERNAL_SERVER_ERROR, "internal")
}

impl ApiErr {
    fn new(status: StatusCode, code: &'static str) -> Self {
        Self {
            status,
            code,
            revision: None,
        }
    }
}

fn base_builder(status: StatusCode) -> hyper::http::response::Builder {
    Response::builder()
        .status(status)
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
}

fn json_resp<T: serde::Serialize>(status: StatusCode, value: &T) -> Resp {
    let body = serde_json::to_vec(value).unwrap_or_default();
    base_builder(status)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CONTENT_LENGTH, body.len())
        .body(HostBody::Full(Some(Bytes::from(body))))
        .expect("static response")
}

fn err_resp(e: ApiErr) -> Resp {
    let mut r = json_resp(
        e.status,
        &ErrorBody {
            error: e.code.to_string(),
            revision: e.revision,
        },
    );
    if e.status == StatusCode::UNAUTHORIZED {
        r.headers_mut()
            .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    }
    r
}

// ---------------------------------------------------------------------------------------------
// Accept loop

async fn serve(
    shared: Arc<Shared>,
    listener: std::net::TcpListener,
    tls: Arc<rustls::ServerConfig>,
    mut shutdown: watch::Receiver<bool>,
) {
    let Ok(listener) = TcpListener::from_std(listener) else {
        return;
    };
    let acceptor = TlsAcceptor::from(tls);
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    // One address cannot take the whole pool.
    let mut by_ip: HashMap<IpAddr, Arc<Semaphore>> = HashMap::new();
    // The watcher lives and dies with the listener.
    let watcher = tokio::spawn(watch_library(shared.clone(), shutdown.clone()));
    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                watcher.abort();
                break;
            }
            accepted = listener.accept() => {
                let Ok((tcp, peer)) = accepted else {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                };
                // Over the connection limit: refuse by closing at once.
                let Ok(permit) = slots.clone().try_acquire_owned() else {
                    drop(tcp);
                    continue;
                };
                by_ip.retain(|_, s| s.available_permits() < MAX_CONNECTIONS_PER_IP);
                let Ok(ip_permit) = by_ip
                    .entry(peer.ip())
                    .or_insert_with(|| Arc::new(Semaphore::new(MAX_CONNECTIONS_PER_IP)))
                    .clone()
                    .try_acquire_owned()
                else {
                    drop(tcp);
                    continue;
                };
                let _ = tcp.set_nodelay(true);
                tokio::spawn(connection(
                    shared.clone(),
                    acceptor.clone(),
                    tcp,
                    peer,
                    (permit, ip_permit),
                    shutdown.clone(),
                ));
            }
        }
    }
}

async fn connection(
    shared: Arc<Shared>,
    acceptor: TlsAcceptor,
    tcp: tokio::net::TcpStream,
    peer: SocketAddr,
    _permit: (OwnedSemaphorePermit, OwnedSemaphorePermit),
    mut shutdown: watch::Receiver<bool>,
) {
    let tls = match tokio::time::timeout(Duration::from_secs(10), acceptor.accept(tcp)).await {
        Ok(Ok(t)) => t,
        _ => return,
    };
    let shared_stall = shared.cfg.stall_timeout;
    // The stream slot of this connection: held until the connection closes (or a new request
    // arrives on it), not merely until the body is handed to the socket.
    let slot: ConnSlot = Arc::default();
    let service = {
        let slot = slot.clone();
        service_fn(move |req: Request<Incoming>| {
            let (shared, slot) = (shared.clone(), slot.clone());
            async move { Ok::<_, Infallible>(route(shared, peer, req, slot).await) }
        })
    };
    let conn = http1::Builder::new()
        .timer(TokioTimer::new())
        // Also the idle limit of a keep-alive connection (its stream permit goes with it).
        .header_read_timeout(Duration::from_secs(10).min(shared_stall.max(Duration::from_secs(1))))
        .max_buf_size(MAX_HEADER_BYTES)
        .keep_alive(true)
        .serve_connection(TokioIo::new(TimedIo::new(tls, shared_stall)), service);
    tokio::pin!(conn);
    tokio::select! {
        _ = &mut conn => {}
        _ = shutdown.changed() => {}
    }
    slot.lock().unwrap_or_else(|e| e.into_inner()).take();
}

/// The stream permit of one connection: taken by its first audio response and held until the
/// connection closes. Later audio responses on the same connection reuse it; no other request
/// (catalog, cover, HEAD) releases it, and it is never released while a response is still being
/// sent. An idle connection is closed by the header-read timeout, which frees the permit.
type ConnSlot = Arc<Mutex<Option<(String, StreamGuard)>>>;

// ---------------------------------------------------------------------------------------------
// Routing

async fn route(
    shared: Arc<Shared>,
    peer: SocketAddr,
    req: Request<Incoming>,
    slot: ConnSlot,
) -> Resp {
    // A browser page must not be able to reach the host.
    if req.headers().contains_key(header::ORIGIN) {
        return err_resp(ApiErr::new(StatusCode::FORBIDDEN, "forbidden"));
    }
    let path = req.uri().path().to_string();
    if path == "/v1/pair" {
        if req.method() != Method::POST {
            return err_resp(ApiErr::new(StatusCode::METHOD_NOT_ALLOWED, "method"));
        }
        return pair(shared, peer, req).await;
    }
    let v2_method = match path.as_str() {
        _ if shared.no_v2.load(Ordering::SeqCst) => None,
        "/v2/hello" | "/v2/events" => Some(Method::GET),
        "/v2/presence" | "/v2/remote" | "/v2/handoff" | "/v2/handoff/result"
        | "/v2/library/ops" | "/v2/sync" => Some(Method::POST),
        _ => None,
    };
    let known = path == "/v1/catalog" || path.starts_with("/v1/tracks/") || v2_method.is_some();
    if !known {
        return err_resp(ApiErr::new(StatusCode::NOT_FOUND, "not_found"));
    }
    if let Some(m) = &v2_method {
        if req.method() != m {
            return err_resp(ApiErr::new(StatusCode::METHOD_NOT_ALLOWED, "method"));
        }
    } else if req.method() != Method::GET && req.method() != Method::HEAD {
        return err_resp(ApiErr::new(StatusCode::METHOD_NOT_ALLOWED, "method"));
    }
    // Authorization comes before anything else is looked at.
    let token = bearer(req.headers());
    let device = {
        let sh = shared.clone();
        tokio::task::spawn_blocking(move || authenticate(&sh, token.as_deref())).await
    };
    let Ok(Some(device_id)) = device else {
        // A revoked or unknown device keeps nothing on this connection.
        slot.lock().unwrap_or_else(|e| e.into_inner()).take();
        return err_resp(ApiErr::new(StatusCode::UNAUTHORIZED, "unauthorized"));
    };
    match path.as_str() {
        "/v2/hello" => {
            let client = req
                .headers()
                .get(CLIENT_ID_HEADER)
                .map(|v| v.to_str().ok().map(str::to_string));
            // What the device can take (only the handoff is looked at): remembered until its
            // next hello, a revoke or a restart.
            let handoff = req
                .headers()
                .get(CAPS_HEADER)
                .and_then(|v| v.to_str().ok())
                .is_some_and(caps_have_handoff);
            shared.hub.note_handoff_cap(&device_id, handoff);
            return hello_route(shared, device_id, client).await;
        }
        "/v2/library/ops" => return ops_route(shared, device_id, req).await,
        "/v2/sync" => return sync_route(shared, device_id, req).await,
        "/v2/events" => {
            return events_route(shared, device_id, req.uri().query().map(str::to_string)).await;
        }
        "/v2/presence" => return presence_route(shared, device_id, req).await,
        "/v2/remote" => return remote_route(shared, device_id, req).await,
        "/v2/handoff" => return handoff_route(shared, device_id, req).await,
        "/v2/handoff/result" => return handoff_result_route(shared, device_id, req).await,
        _ => {}
    }
    if path == "/v1/catalog" {
        if req.method() != Method::GET {
            return err_resp(ApiErr::new(StatusCode::METHOD_NOT_ALLOWED, "method"));
        }
        return catalog_route(shared, device_id, req.uri().query().map(str::to_string)).await;
    }
    // /v1/tracks/{id}/audio | cover
    let parts: Vec<&str> = path.split('/').collect();
    let (id, what) = match parts.as_slice() {
        ["", "v1", "tracks", id, what] if is_uuid_like(id) => (id.to_string(), *what),
        _ => return err_resp(ApiErr::new(StatusCode::NOT_FOUND, "not_found")),
    };
    match what {
        "audio" => audio_route(shared, device_id, id, req, slot).await,
        "cover" => cover_route(shared, device_id, id).await,
        _ => err_resp(ApiErr::new(StatusCode::NOT_FOUND, "not_found")),
    }
}

fn bearer(headers: &HeaderMap) -> Option<String> {
    let v = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let t = v.strip_prefix("Bearer ")?.trim();
    (!t.is_empty() && t.len() <= 128).then(|| t.to_string())
}

/// The device a token belongs to. Compares against every active digest with no early exit.
fn authenticate(shared: &Shared, token: Option<&str>) -> Option<String> {
    let token = token?;
    let digest: [u8; 32] = Sha256::digest(token.as_bytes()).into();
    let devices = shared.store.lan_active_device_digests().ok()?;
    let mut found: Option<String> = None;
    for (id, d) in devices {
        if bool::from(d.ct_eq(&digest)) {
            found = Some(id);
        }
    }
    if let Some(id) = &found {
        let _ = shared.store.lan_touch_device(id);
    }
    found
}

// ---------------------------------------------------------------------------------------------
// Pairing

async fn pair(shared: Arc<Shared>, peer: SocketAddr, req: Request<Incoming>) -> Resp {
    let too_big = req
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<usize>().ok())
        .is_some_and(|n| n > MAX_PAIR_BODY);
    if too_big {
        return err_resp(ApiErr::new(StatusCode::PAYLOAD_TOO_LARGE, "too_large"));
    }
    let body = Limited::new(req.into_body(), MAX_PAIR_BODY);
    let collected = tokio::time::timeout(Duration::from_secs(10), body.collect()).await;
    let bytes = match collected {
        Ok(Ok(c)) => c.to_bytes(),
        Ok(Err(_)) => return err_resp(ApiErr::new(StatusCode::PAYLOAD_TOO_LARGE, "too_large")),
        Err(_) => return err_resp(ApiErr::new(StatusCode::REQUEST_TIMEOUT, "timeout")),
    };
    let Ok(request) = serde_json::from_slice::<PairRequest>(&bytes) else {
        return err_resp(ApiErr::new(StatusCode::BAD_REQUEST, "bad_request"));
    };
    if request.code.len() > 16 {
        return err_resp(ApiErr::new(StatusCode::BAD_REQUEST, "bad_request"));
    }
    if request
        .client_id
        .as_deref()
        .is_some_and(|c| !is_uuid_like(c))
    {
        return err_resp(ApiErr::new(StatusCode::BAD_REQUEST, "bad_request"));
    }
    match shared.pairing.attempt(peer.ip(), &request.code) {
        Attempt::Accepted => {}
        Attempt::Closed | Attempt::Expired => {
            return err_resp(ApiErr::new(StatusCode::FORBIDDEN, "pairing_closed"));
        }
        Attempt::Wrong => return err_resp(ApiErr::new(StatusCode::FORBIDDEN, "invalid_code")),
        Attempt::RateLimited => {
            return err_resp(ApiErr::new(StatusCode::TOO_MANY_REQUESTS, "rate_limited"));
        }
    }
    // The owner now decides.
    let label = clean_label(&request.label, "Cihaz");
    // A phone identity an active device already holds: the owner is told which device the
    // new pairing replaces. Only the owner's approval of that dialog revokes it, and only
    // that very device, in the write that registers the new one.
    let holder = match request.client_id.as_deref() {
        Some(c) => {
            let sh = shared.clone();
            let c = c.to_string();
            tokio::task::spawn_blocking(move || sh.store.lan_client_holder(&c))
                .await
                .ok()
                .and_then(Result::ok)
                .flatten()
        }
        None => None,
    };
    let approval = PairApproval {
        label: label.clone(),
        peer: peer.ip(),
        replaces: holder.as_ref().map(|(_, l)| clean_label(l, "Cihaz")),
    };
    let approver = shared.approver.clone();
    let asked = tokio::task::spawn_blocking(move || approver.decide(&approval));
    let decision = match tokio::time::timeout(
        shared.cfg.approve_timeout + Duration::from_secs(5),
        asked,
    )
    .await
    {
        Ok(Ok(d)) if d.approved => d,
        _ => return err_resp(ApiErr::new(StatusCode::FORBIDDEN, "denied")),
    };
    let allow_control = decision.allow_control;
    let allow_edit = decision.allow_edit;
    let mut rng = StdRng::from_os_rng();
    let mut raw = [0u8; 32];
    rng.fill_bytes(&mut raw);
    let token = URL_SAFE_NO_PAD.encode(raw);
    let digest: [u8; 32] = Sha256::digest(token.as_bytes()).into();
    let device_id = uuid::Uuid::new_v4().to_string();
    // Registration happens under the gate and only while this session is still running and
    // the client is still waiting; a client that went away before it got the token leaves no
    // device behind (the guard below removes it).
    let session = shared
        .stopped
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let slot = Arc::new(PairSlot::default());
    let guard = PairGuard {
        shared: shared.clone(),
        device_id: device_id.clone(),
        slot: slot.clone(),
        armed: true,
    };
    let host_label = {
        let sh = shared.clone();
        let (did, lbl) = (device_id.clone(), label.clone());
        let client_id = request.client_id.clone();
        let replace = holder.as_ref().map(|(id, _)| id.clone());
        let slot = slot.clone();
        let stored = tokio::task::spawn_blocking(move || {
            let _gate = sh.gate.lock().unwrap_or_else(|e| e.into_inner());
            if session.load(Ordering::SeqCst) || slot.abandoned.load(Ordering::SeqCst) {
                return Ok(None);
            }
            // The owner's choice for the control permission is part of the same write: the device
            // never exists with a permission the owner did not give.
            // One write: the device, its phone identity and (when the owner approved the
            // dialog naming it) the revoke of the older device holding that identity.
            let revoked = match sh.store.lan_pair_device(
                &did,
                &lbl,
                &digest,
                allow_control,
                allow_edit,
                client_id.as_deref(),
                replace.as_deref(),
            )? {
                Ok(r) => r,
                Err(_) => return Ok(Some(Err(()))),
            };
            if !revoked.is_empty() {
                // Same effects as a revoke by the owner: live connections of the replaced
                // device are cut, a command that sees the new epoch re-reads the permission.
                sh.perm_epoch.fetch_add(1, Ordering::SeqCst);
                for old in &revoked {
                    sh.hub.drop_device(old);
                    if let Some(flag) = sh
                        .cancel
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(old)
                    {
                        flag.store(true, Ordering::SeqCst);
                    }
                }
            }
            sh.store.lan_host_state(&sh.host_id).map(|st| Some(Ok(st)))
        })
        .await;
        match stored {
            Ok(Ok(Some(Ok(state)))) => state.label,
            Ok(Ok(Some(Err(())))) => {
                // The identity moved under the dialog (or the shown device changed): nothing
                // was written; the owner has to start again.
                return err_resp(ApiErr::new(StatusCode::CONFLICT, "client_id_conflict"));
            }
            Ok(Ok(None)) => {
                return err_resp(ApiErr::new(StatusCode::SERVICE_UNAVAILABLE, "stopped"));
            }
            _ => return err_resp(ApiErr::new(StatusCode::INTERNAL_SERVER_ERROR, "internal")),
        }
    };
    // The guard stays armed until the response carrying the token is handed to the
    // connection: a stop or a dropped connection before that removes the device again.
    let body = serde_json::to_vec(&PairResponse {
        host_id: shared.host_id.clone(),
        host_label: clean_label(&host_label, "Flowy"),
        device_id,
        token,
    })
    .unwrap_or_default();
    base_builder(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CONTENT_LENGTH, body.len())
        .body(HostBody::Held {
            bytes: Some(Bytes::from(body)),
            hold: Some(Box::new(guard)),
        })
        .expect("static response")
}

/// Shared between a pairing request and its cleanup guard.
#[derive(Default)]
struct PairSlot {
    abandoned: AtomicBool,
}

/// Dropped while still armed = the request future was cancelled (connection closed) before
/// the response went out: the device it may have registered is removed, under the gate so it
/// cannot race the registration.
struct PairGuard {
    shared: Arc<Shared>,
    device_id: String,
    slot: Arc<PairSlot>,
    armed: bool,
}

impl crate::stream::Hold for PairGuard {
    fn handed_over(&mut self) {
        self.armed = false;
    }
}

impl Drop for PairGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let (shared, id, slot) = (
            self.shared.clone(),
            self.device_id.clone(),
            self.slot.clone(),
        );
        let work = move || {
            let _gate = shared.gate.lock().unwrap_or_else(|e| e.into_inner());
            slot.abandoned.store(true, Ordering::SeqCst);
            let _ = shared.store.lan_delete_device(&id);
        };
        match tokio::runtime::Handle::try_current() {
            Ok(h) => {
                h.spawn_blocking(work);
            }
            Err(_) => work(),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Catalog

#[derive(Clone)]
struct CatalogQuery {
    since: Option<i64>,
    cursor: Option<String>,
    limit: usize,
    /// `scope=account` (edit-enabled devices only).
    account: bool,
    /// The library generation the phone last saw (account scope).
    gen_known: Option<String>,
    /// `mode=incremental&inc=<scan>`: the previous refresh's token (account scope).
    inc: Option<String>,
    /// `likes=0`: the account scope without its likes.
    no_likes: bool,
}

fn parse_query(q: Option<&str>) -> Result<CatalogQuery, ApiErr> {
    let bad = || ApiErr::new(StatusCode::BAD_REQUEST, "bad_request");
    let mut out = CatalogQuery {
        since: None,
        cursor: None,
        limit: DEFAULT_PAGE,
        account: false,
        gen_known: None,
        inc: None,
        no_likes: false,
    };
    for pair in q.unwrap_or("").split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        if v.len() > 160 {
            return Err(bad());
        }
        match k {
            "since" => out.since = Some(v.parse().map_err(|_| bad())?),
            "scope" => match v {
                "account" => out.account = true,
                "published" | "" => {}
                _ => return Err(bad()),
            },
            "gen" => {
                if !is_uuid_like(v) {
                    return Err(bad());
                }
                out.gen_known = Some(v.to_string());
            }
            "mode" => match v {
                "incremental" | "full" | "" => {}
                _ => return Err(bad()),
            },
            "inc" => {
                if !v
                    .bytes()
                    .all(|b| b.is_ascii_digit() || b == b'-' || b == b'.')
                {
                    return Err(bad());
                }
                out.inc = Some(v.to_string());
            }
            "likes" => out.no_likes = v == "0",
            "limit" => out.limit = v.parse::<usize>().map_err(|_| bad())?.clamp(1, MAX_PAGE),
            "cursor" => {
                if v.is_empty()
                    || !v
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                {
                    return Err(bad());
                }
                out.cursor = Some(v.to_string());
            }
            _ => {}
        }
    }
    Ok(out)
}

#[derive(Debug, PartialEq, Eq)]
enum Section {
    Tracks(Option<String>),
    Rest(usize),
}

fn encode_cursor(rev: i64, s: &Section) -> String {
    match s {
        Section::Tracks(after) => format!("v1.{rev}.t.{}", after.as_deref().unwrap_or("")),
        Section::Rest(off) => format!("v1.{rev}.r.{off}"),
    }
}

fn parse_cursor(c: &str) -> Option<(i64, Section)> {
    let mut it = c.split('.');
    (it.next()? == "v1").then_some(())?;
    let rev: i64 = it.next()?.parse().ok()?;
    let kind = it.next()?;
    let val = it.next().unwrap_or("");
    if it.next().is_some() {
        return None;
    }
    match kind {
        "t" => (val.is_empty() || is_uuid_like(val)).then(|| {
            (
                rev,
                Section::Tracks(Some(val.to_string()).filter(|v| !v.is_empty())),
            )
        }),
        "r" => Some((rev, Section::Rest(val.parse().ok()?))),
        _ => None,
    }
}

fn current_revision(shared: &Shared, force: bool) -> anyhow::Result<i64> {
    let mut cache = shared.revision.lock().unwrap_or_else(|e| e.into_inner());
    if !force
        && let Some((at, rev)) = *cache
        && at.elapsed() < shared.cfg.revision_recheck
    {
        return Ok(rev);
    }
    let mut rev = shared.store.lan_sync_revision()?;
    // Tracks whose live file no longer matches the catalog change the revision, so receivers
    // refresh (the index is stale until the next scan).
    let stale = shared
        .stale_marked
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if !stale.is_empty() {
        let mut keys: Vec<&String> = stale.iter().collect();
        keys.sort();
        let mut h = Sha256::new();
        h.update(rev.to_le_bytes());
        for k in keys {
            h.update(k.as_bytes());
        }
        let d = h.finalize();
        rev = i64::from_le_bytes(d[..8].try_into().expect("8 bytes")) & i64::MAX;
    }
    *cache = Some((Instant::now(), rev));
    Ok(rev)
}

fn cap(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

pub(crate) fn track_row(t: &LocalTrackRecord) -> CatalogRow {
    CatalogRow::Track {
        id: t.id.clone(),
        title: cap(&t.title, 512),
        artists: t.artists.iter().take(32).map(|a| cap(a, 256)).collect(),
        album: t.album.as_deref().map(|a| cap(a, 512)),
        duration_ms: t.duration_ms,
        container: t.container.clone(),
        size: t.size_bytes,
        rev: media_rev(t),
        cover: t.cover_key.is_some(),
    }
}

/// Rows of the playlists-then-likes section, `[off, off + n)`, and whether more follow.
fn rest_rows(shared: &Shared, off: usize, n: usize) -> anyhow::Result<(Vec<CatalogRow>, bool)> {
    struct Window {
        off: usize,
        n: usize,
        idx: usize,
        out: Vec<CatalogRow>,
        more: bool,
    }
    impl Window {
        fn push(&mut self, row: CatalogRow) {
            if !self.more {
                if self.idx >= self.off {
                    if self.out.len() < self.n {
                        self.out.push(row);
                    } else {
                        self.more = true;
                    }
                }
                self.idx += 1;
            }
        }
    }
    let mut w = Window {
        off,
        n,
        idx: 0,
        out: Vec::new(),
        more: false,
    };
    for p in shared.store.lan_published_playlists()? {
        if w.more {
            break;
        }
        let entries = shared.store.lan_playlist_entries(p.playlist_id)?;
        w.push(CatalogRow::Playlist {
            id: p.public_id.clone(),
            name: cap(&p.name, 256),
            count: u32::try_from(entries.len()).unwrap_or(u32::MAX),
            updated_at: None,
        });
        for (i, entry) in entries.into_iter().enumerate() {
            w.push(CatalogRow::PlaylistEntry {
                playlist: p.public_id.clone(),
                pos: u32::try_from(i).unwrap_or(u32::MAX),
                entry,
                uid: None,
            });
        }
    }
    if !w.more {
        for (i, entry) in shared.store.lan_likes_entries()?.into_iter().enumerate() {
            w.push(CatalogRow::Like {
                pos: u32::try_from(i).unwrap_or(u32::MAX),
                entry,
            });
        }
    }
    Ok((w.out, w.more))
}

fn catalog_page(shared: &Shared, q: CatalogQuery) -> Result<CatalogPage, ApiErr> {
    let first = q.cursor.is_none();
    let rev = current_revision(shared, first).map_err(internal_err)?;
    let section = match &q.cursor {
        None => Section::Tracks(None),
        Some(c) => {
            let (cursor_rev, section) = parse_cursor(c)
                .ok_or_else(|| ApiErr::new(StatusCode::BAD_REQUEST, "bad_cursor"))?;
            if cursor_rev != rev {
                return Err(ApiErr {
                    status: StatusCode::CONFLICT,
                    code: "stale_cursor",
                    revision: Some(rev),
                });
            }
            section
        }
    };
    let host_id = shared.host_id.clone();
    if first && q.since == Some(rev) {
        return Ok(CatalogPage {
            host_id,
            revision: rev,
            unchanged: true,
            rows: Vec::new(),
            next: None,
            library_gen: None,
            device_applied_seq: None,
            truncated: false,
            scan: None,
        });
    }
    let mut rows = Vec::new();
    let next;
    let base_off = match &section {
        Section::Rest(o) => *o,
        Section::Tracks(_) => 0,
    };
    match section {
        Section::Tracks(after) => {
            let page = shared
                .store
                .lan_published_tracks_page(after.as_deref(), q.limit + 1)
                .map_err(internal_err)?;
            if page.len() > q.limit {
                let kept = &page[..q.limit];
                rows.extend(kept.iter().map(track_row));
                next = Some(encode_cursor(
                    rev,
                    &Section::Tracks(kept.last().map(|t| t.id.clone())),
                ));
            } else {
                rows.extend(page.iter().map(track_row));
                let (rest, more) =
                    rest_rows(shared, 0, q.limit - rows.len()).map_err(internal_err)?;
                let taken = rest.len();
                rows.extend(rest);
                next = more.then(|| encode_cursor(rev, &Section::Rest(taken)));
            }
        }
        Section::Rest(off) => {
            let (rest, more) = rest_rows(shared, off, q.limit).map_err(internal_err)?;
            let taken = rest.len();
            rows.extend(rest);
            next = more.then(|| encode_cursor(rev, &Section::Rest(off + taken)));
        }
    }
    // A page never exceeds the byte budget the receiver will accept: cut it and point the
    // cursor at the first row that was left out.
    let mut next = next;
    let mut used = 512usize;
    let mut keep = rows.len();
    for (i, r) in rows.iter().enumerate() {
        used += serde_json::to_vec(r).map(|v| v.len() + 1).unwrap_or(0);
        if used > CATALOG_PAGE_BUDGET && i > 0 {
            keep = i;
            break;
        }
    }
    if keep < rows.len() {
        rows.truncate(keep);
        let tracks = rows
            .iter()
            .take_while(|r| matches!(r, CatalogRow::Track { .. }))
            .count();
        next = Some(if tracks == keep {
            let last = match rows.last() {
                Some(CatalogRow::Track { id, .. }) => Some(id.clone()),
                _ => None,
            };
            encode_cursor(rev, &Section::Tracks(last))
        } else {
            encode_cursor(rev, &Section::Rest(base_off + keep - tracks))
        });
    }
    Ok(CatalogPage {
        host_id,
        revision: rev,
        unchanged: false,
        rows,
        next,
        library_gen: None,
        device_applied_seq: None,
        truncated: false,
        scan: None,
    })
}

/// Largest JSON a catalog page may reach (the receiver refuses more than 256 KiB).
const CATALOG_PAGE_BUDGET: usize = 240 * 1024;

/// Under the gate: the device is still active (and, for a track, the track is still
/// published). Returns the device's cancellation flag, registered in the same critical
/// section, so a revoke that comes later cuts the response body before its first byte.
fn ensure_active(
    shared: &Shared,
    device: &str,
    track: Option<&str>,
) -> Result<(Arc<AtomicBool>, u64), ApiErr> {
    let _gate = shared.gate.lock().unwrap_or_else(|e| e.into_inner());
    if !shared.store.lan_device_active(device).unwrap_or(false) {
        return Err(ApiErr::new(StatusCode::UNAUTHORIZED, "unauthorized"));
    }
    if let Some(t) = track
        && shared
            .store
            .lan_published_track(t)
            .map_err(internal_err)?
            .is_none()
    {
        return Err(ApiErr::new(StatusCode::NOT_FOUND, "not_found"));
    }
    Ok((
        device_flag(shared, device),
        shared.scope_epoch.load(Ordering::SeqCst),
    ))
}

/// The account scope of the catalog for one device: allowed only with the edit permission.
fn account_catalog(shared: &Shared, device: &str, q: &CatalogQuery) -> Result<CatalogPage, ApiErr> {
    let perms = shared
        .store
        .lan_device_perms(device)
        .map_err(internal_err)?
        .filter(|p| p.active)
        .ok_or_else(|| ApiErr::new(StatusCode::UNAUTHORIZED, "unauthorized"))?;
    if !perms.allow_edit {
        return Err(ApiErr::new(StatusCode::FORBIDDEN, "edits_off"));
    }
    if q.cursor.is_none() {
        // Writes the desktop made since the watcher last looked count before this answer.
        observe_library(shared);
    }
    let key = perms.client_id.unwrap_or_else(|| device.to_string());
    let pub_rev = current_revision(shared, false).map_err(internal_err)?;
    account_page(
        &shared.store,
        &shared.host_id,
        &key,
        &AccountQuery {
            since: q.since,
            gen_known: q.gen_known.clone(),
            cursor: q.cursor.clone(),
            limit: q.limit,
            inc: q.inc.clone(),
            no_likes: q.no_likes,
            pub_rev,
            now: now_secs(),
        },
        MAX_ACCOUNT_PLAYLISTS,
    )
    .map_err(|e| match e {
        AccountErr::BadCursor => ApiErr::new(StatusCode::BAD_REQUEST, "bad_cursor"),
        AccountErr::Internal(e) => internal_err(e),
    })
}

/// Counts a change the host did not make through the ops route: when the library stamp moved,
/// `library_seq` moves too. Returns the sequence now. The first observation after the host
/// started counts as a change (the stamp is not persisted, so a change made while the host was
/// off cannot be told apart).
fn observe_library(shared: &Shared) -> Option<i64> {
    let mut last = shared.last_stamp.lock().unwrap_or_else(|e| e.into_inner());
    observe_with(shared, &mut last)
}

/// [`observe_library`] for a caller that holds `last_stamp` already.
fn observe_with(shared: &Shared, last: &mut Option<u64>) -> Option<i64> {
    let stamp = shared.store.lan_library_stamp().ok()?;
    if *last != Some(stamp) {
        if shared.write_store.lan_bump_library_seq().is_ok() {
            *last = Some(stamp);
        }
        return shared.store.lan_library_seq_gen().ok().map(|(s, _)| s);
    }
    shared.store.lan_library_seq_gen().ok().map(|(s, _)| s)
}

async fn catalog_route(shared: Arc<Shared>, device: String, query: Option<String>) -> Resp {
    let q = match parse_query(query.as_deref()) {
        Ok(q) => q,
        Err(e) => return err_resp(e),
    };
    let scope_epoch = shared.scope_epoch.clone();
    let work = tokio::task::spawn_blocking(move || {
        // The page is computed against one publish scope; the final check (under the gate)
        // must see the same scope, otherwise it is computed again.
        let mut attempts = 0;
        let (page, flag, epoch) = loop {
            let before = shared.scope_epoch.load(Ordering::SeqCst);
            let page = if q.account {
                account_catalog(&shared, &device, &q)?
            } else {
                catalog_page(&shared, q.clone())?
            };
            let (flag, epoch) = ensure_active(&shared, &device, None)?;
            if epoch == before {
                break (page, flag, epoch);
            }
            attempts += 1;
            if attempts >= 3 {
                return Err(ApiErr::new(StatusCode::SERVICE_UNAVAILABLE, "busy"));
            }
        };
        if !shared.cfg.admit_delay.is_zero() {
            std::thread::sleep(shared.cfg.admit_delay);
        }
        let body = serde_json::to_vec(&page).map_err(internal_err)?;
        Ok::<_, ApiErr>((body, flag, epoch))
    })
    .await;
    match work {
        Ok(Ok((body, flag, epoch))) => base_builder(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::CONTENT_LENGTH, body.len())
            .body(HostBody::Guarded {
                bytes: Some(Bytes::from(body)),
                cancel: flag,
                scopes: vec![(scope_epoch, epoch)],
            })
            .expect("static response"),
        Ok(Err(e)) => err_resp(e),
        Err(_) => err_resp(ApiErr::new(StatusCode::INTERNAL_SERVER_ERROR, "internal")),
    }
}

// ---------------------------------------------------------------------------------------------
// v2: live events, presence, remote control (S1)

/// Reads a request body of at most `max` bytes (a longer one is refused before it is read when
/// it declares its length, and while reading when it does not).
async fn read_body(req: Request<Incoming>, max: usize) -> Result<Bytes, ApiErr> {
    let too_big = req
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<usize>().ok())
        .is_some_and(|n| n > max);
    if too_big {
        return Err(ApiErr::new(StatusCode::PAYLOAD_TOO_LARGE, "too_large"));
    }
    let body = Limited::new(req.into_body(), max);
    match tokio::time::timeout(Duration::from_secs(10), body.collect()).await {
        Ok(Ok(c)) => Ok(c.to_bytes()),
        Ok(Err(_)) => Err(ApiErr::new(StatusCode::PAYLOAD_TOO_LARGE, "too_large")),
        Err(_) => Err(ApiErr::new(StatusCode::REQUEST_TIMEOUT, "timeout")),
    }
}

/// `(active, control)` of a device, read under the gate (so a permission change is either
/// before or after this answer, never in the middle).
fn permissions(shared: &Shared, device: &str) -> Result<(u64, bool), ApiErr> {
    permissions_with_device_epoch(shared, device).map(|(epoch, _, control)| (epoch, control))
}

/// Like [`permissions`], plus the device's own permission epoch (it moves on every change of
/// its control permission, on or off), both read under the same gate.
fn permissions_with_device_epoch(
    shared: &Shared,
    device: &str,
) -> Result<(u64, u64, bool), ApiErr> {
    let _gate = shared.gate.lock().unwrap_or_else(|e| e.into_inner());
    let epoch = shared.perm_epoch.load(Ordering::SeqCst);
    let device_epoch = shared.hub.epoch_of(device);
    match shared.store.lan_device_permissions(device) {
        Ok(Some((true, control))) => Ok((epoch, device_epoch, control)),
        Ok(_) => Err(ApiErr::new(StatusCode::UNAUTHORIZED, "unauthorized")),
        Err(_) => Err(ApiErr::new(StatusCode::INTERNAL_SERVER_ERROR, "internal")),
    }
}

fn control_off() -> ApiErr {
    ApiErr::new(StatusCode::FORBIDDEN, "control_off")
}

fn now_secs() -> i64 {
    i64::try_from(now_ms() / 1000).unwrap_or(0)
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn ops_error(e: OpsError) -> ApiErr {
    match e {
        OpsError::Unauthorized => ApiErr::new(StatusCode::UNAUTHORIZED, "unauthorized"),
        OpsError::EditsOff => ApiErr::new(StatusCode::FORBIDDEN, "edits_off"),
        OpsError::ClientConflict => ApiErr::new(StatusCode::CONFLICT, "client_id_conflict"),
        OpsError::ClientMismatch => ApiErr::new(StatusCode::FORBIDDEN, "client_id_mismatch"),
        OpsError::Internal => ApiErr::new(StatusCode::INTERNAL_SERVER_ERROR, "internal"),
    }
}

async fn hello_route(shared: Arc<Shared>, device: String, client: Option<Option<String>>) -> Resp {
    let work = tokio::task::spawn_blocking(move || -> Result<HelloResponse, ApiErr> {
        // The phone identity binds lazily on its first hello (a bad one is a bad request). A
        // bind that fails because of another device or a different identity never breaks the
        // hello (events, presence and remote control keep working): the device just gets no
        // edit permission and `client_state` says why. Only `ops` answers 409/403.
        let mut client_state: Option<&'static str> = None;
        match client {
            Some(None) => return Err(ApiErr::new(StatusCode::BAD_REQUEST, "bad_request")),
            Some(Some(c)) => {
                if !is_uuid_like(&c) {
                    return Err(ApiErr::new(StatusCode::BAD_REQUEST, "bad_request"));
                }
                match shared
                    .write_store
                    .lan_bind_client(&device, &c)
                    .map_err(internal_err)?
                {
                    Ok(_) => {}
                    Err(OpsError::ClientConflict) => client_state = Some("conflict"),
                    Err(OpsError::ClientMismatch) => client_state = Some("mismatch"),
                    Err(e) => return Err(ops_error(e)),
                }
            }
            None => {}
        }
        let (_, control) = permissions(&shared, &device)?;
        let perms = shared
            .store
            .lan_device_perms(&device)
            .map_err(internal_err)?
            .ok_or_else(|| ApiErr::new(StatusCode::UNAUTHORIZED, "unauthorized"))?;
        let epoch = shared.hub.epoch_of(&device);
        let revision = current_revision(&shared, false).map_err(internal_err)?;
        let may_edit = perms.allow_edit && client_state.is_none();
        let (account_revision, library_gen) = if may_edit {
            let seq = observe_library(&shared);
            let gen_ = shared.store.lan_library_seq_gen().ok();
            (seq.or(gen_.as_ref().map(|g| g.0)), gen_.map(|g| g.1))
        } else {
            (None, None)
        };
        Ok(HelloResponse {
            proto: PROTO_V2,
            host_id: shared.host_id.clone(),
            catalog_revision: revision,
            perms: HelloPerms {
                control,
                edits: may_edit,
                epoch,
            },
            caps: [
                "events",
                "presence",
                "remote_basic",
                CAP_LIBRARY_OPS,
                CAP_HANDOFF,
                CAP_LIBRARY_PLAYLISTS,
                CAP_LIBRARY_LIKES_IMPORT,
                CAP_SYNC_RECORDS,
            ]
            .iter()
            .map(|c| c.to_string())
            .collect(),
            server_now_ms: now_ms(),
            limits: HelloLimits {
                max_presence_bytes: MAX_PRESENCE_BYTES,
                max_remote_body: MAX_REMOTE_BODY,
                max_events_bytes: MAX_EVENTS_BYTES,
            },
            account_revision,
            library_gen,
            client_state: client_state.map(str::to_string),
        })
    })
    .await;
    match work {
        Ok(Ok(h)) => json_resp(StatusCode::OK, &h),
        Ok(Err(e)) => err_resp(e),
        Err(_) => err_resp(ApiErr::new(StatusCode::INTERNAL_SERVER_ERROR, "internal")),
    }
}

/// `(since, wait, epoch)`: `epoch` is the permission epoch the client last heard of; when it
/// differs from the device's current one the poll answers at once (a change that happened while
/// no poll was open). Absent = no comparison.
fn parse_events_query(q: Option<&str>) -> Result<(u64, u64, Option<u64>), ApiErr> {
    let bad = || ApiErr::new(StatusCode::BAD_REQUEST, "bad_request");
    let (mut since, mut wait, mut known) = (0u64, MAX_WAIT_SECS, None);
    for pair in q.unwrap_or("").split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        if v.len() > 24 {
            return Err(bad());
        }
        match k {
            "since" => since = v.parse().map_err(|_| bad())?,
            "wait" => wait = v.parse::<u64>().map_err(|_| bad())?.clamp(1, MAX_WAIT_SECS),
            "epoch" => known = Some(v.parse::<u64>().map_err(|_| bad())?),
            _ => {}
        }
    }
    Ok((since, wait, known))
}

/// What a resync starts from: the catalog revision now and, when the device may see it, what the
/// host is playing.
fn snapshot(shared: &Shared, control: bool, edits: bool) -> Vec<LiveEvent> {
    let mut out = Vec::new();
    if let Ok(revision) = current_revision(shared, false) {
        let account_revision = if edits {
            shared.store.lan_library_seq_gen().ok().map(|(s, _)| s)
        } else {
            None
        };
        out.push(LiveEvent::CatalogHint {
            revision,
            account_revision,
        });
    }
    if control && let Some(presence) = shared.hub.host_presence() {
        out.push(LiveEvent::Player {
            from: FROM_HOST.to_string(),
            presence,
        });
    }
    out
}

/// A counted use of a per-device resource (long-poll slot, body reader), released on drop.
struct Ticket {
    shared: Arc<Shared>,
    device: String,
    long_poll: bool,
}

/// Bodies a device may be sending at once.
const MAX_BODIES_PER_DEVICE: usize = 4;

fn take_ticket(shared: &Arc<Shared>, device: &str, long_poll: bool) -> Option<Ticket> {
    let (map, max_devices, per_device) = if long_poll {
        (&shared.lp_active, MAX_LONG_POLLS, usize::MAX)
    } else {
        (&shared.body_active, usize::MAX, MAX_BODIES_PER_DEVICE)
    };
    {
        let mut m = map.lock().unwrap_or_else(|e| e.into_inner());
        let n = m.get(device).copied().unwrap_or(0);
        if (n == 0 && m.len() >= max_devices) || n >= per_device {
            return None;
        }
        m.insert(device.to_string(), n + 1);
    }
    Some(Ticket {
        shared: shared.clone(),
        device: device.to_string(),
        long_poll,
    })
}

impl Drop for Ticket {
    fn drop(&mut self) {
        let map = if self.long_poll {
            &self.shared.lp_active
        } else {
            &self.shared.body_active
        };
        let mut m = map.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = m.get_mut(&self.device) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                m.remove(&self.device);
            }
        }
    }
}

/// The end of a long poll, under the gate: the device is checked once more (a revoke that landed
/// while it waited ends in 401 and creates nothing), the events are taken with the permission as
/// it is now, and the epoch the answer was made under is recorded so a change after this point
/// cuts the body before its first byte.
struct Finished {
    delivery: crate::hub::Delivery,
    control: bool,
    edits: bool,
    sync_seq: Option<i64>,
    sync_events_seq: Option<i64>,
    flag: Arc<AtomicBool>,
    epoch: u64,
}

fn finish_poll(shared: &Shared, device: &str, since: u64) -> Result<Finished, ApiErr> {
    let _gate = shared.gate.lock().unwrap_or_else(|e| e.into_inner());
    let epoch = shared.perm_epoch.load(Ordering::SeqCst);
    let (control, edits) = match shared.store.lan_device_perms(device) {
        Ok(Some(p)) if p.active => (p.allow_control, p.allow_edit),
        Ok(_) => return Err(ApiErr::new(StatusCode::UNAUTHORIZED, "unauthorized")),
        Err(_) => return Err(ApiErr::new(StatusCode::INTERNAL_SERVER_ERROR, "internal")),
    };
    let now = Instant::now();
    shared.hub.touch_poll(device, now);
    let delivery = shared
        .hub
        .events_for_edits(device, since, control, edits, now)
        .map_err(|_| ApiErr::new(StatusCode::SERVICE_UNAVAILABLE, "busy"))?;
    Ok(Finished {
        delivery,
        control,
        edits,
        sync_seq: shared.store.sync_seq_for(device),
        sync_events_seq: shared.store.sync_events_seq_for(device),
        flag: device_flag(shared, device),
        epoch,
    })
}

/// `GET /v2/events`: the long poll. Waits without holding the gate or a store lock; a device holds
/// one of the few long-poll slots at most (the connection pool keeps room for media and catalog
/// requests); a newer poll of the same device wakes and replaces this one; a revoke or a change
/// of the device's control permission ends it at once. The answer is made under the gate against
/// the permission as it is then and its body is cut if the permission moves afterwards.
async fn events_route(shared: Arc<Shared>, device: String, query: Option<String>) -> Resp {
    let (since, wait, known_epoch) = match parse_events_query(query.as_deref()) {
        Ok(v) => v,
        Err(e) => return err_resp(e),
    };
    if !shared.hub.allow(&device, RateKind::Poll, Instant::now()) {
        return err_resp(ApiErr::new(StatusCode::TOO_MANY_REQUESTS, "rate_limited"));
    }
    let Some(_slot) = take_ticket(&shared, &device, true) else {
        return err_resp(ApiErr::new(StatusCode::TOO_MANY_REQUESTS, "busy"));
    };
    // Permission, device epoch and the poll's own queue are taken in one step under the gate: a
    // revoke that lands later finds the queue and removes it, one that landed earlier refuses.
    let started = {
        let (sh, dev) = (shared.clone(), device.clone());
        tokio::task::spawn_blocking(move || -> Result<(u64, bool, u64, u64), ApiErr> {
            let _gate = sh.gate.lock().unwrap_or_else(|e| e.into_inner());
            let epoch = sh.perm_epoch.load(Ordering::SeqCst);
            let control = match sh.store.lan_device_permissions(&dev) {
                Ok(Some((true, control))) => control,
                Ok(_) => return Err(ApiErr::new(StatusCode::UNAUTHORIZED, "unauthorized")),
                Err(_) => {
                    return Err(ApiErr::new(StatusCode::INTERNAL_SERVER_ERROR, "internal"));
                }
            };
            let poll_gen = sh
                .hub
                .begin_poll(&dev, Instant::now())
                .map_err(|_| ApiErr::new(StatusCode::SERVICE_UNAVAILABLE, "busy"))?;
            Ok((epoch, control, poll_gen, sh.hub.epoch_of(&dev)))
        })
        .await
    };
    let (mut epoch, mut control, poll_gen, mut dev_epoch) = match started {
        Ok(Ok(p)) => p,
        Ok(Err(e)) => return err_resp(e),
        Err(_) => return err_resp(ApiErr::new(StatusCode::INTERNAL_SERVER_ERROR, "internal")),
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(wait);
    // The device last heard of another epoch: something changed while no poll was open.
    let mut closed_by_permission = known_epoch.is_some_and(|k| k != dev_epoch);
    loop {
        // Interest is registered before the state is read: a push in between wakes us.
        let notified = shared.hub.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if shared.perm_epoch.load(Ordering::SeqCst) != epoch {
            let (sh, dev) = (shared.clone(), device.clone());
            match tokio::task::spawn_blocking(move || permissions(&sh, &dev)).await {
                Ok(Ok((e, c))) => {
                    let now_dev = shared.hub.epoch_of(&device);
                    closed_by_permission |= c != control || now_dev != dev_epoch;
                    dev_epoch = now_dev;
                    epoch = e;
                    control = c;
                }
                Ok(Err(e)) => return err_resp(e),
                Err(_) => {
                    return err_resp(ApiErr::new(StatusCode::INTERNAL_SERVER_ERROR, "internal"));
                }
            }
        }
        let now = Instant::now();
        let replaced = !shared.hub.poll_current(&device, poll_gen);
        let stopped = shared
            .stopped
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .load(Ordering::SeqCst);
        if closed_by_permission
            || replaced
            || stopped
            || shared.hub.has_news(&device, since, control, now)
        {
            break;
        }
        match tokio::time::timeout_at(deadline, notified).await {
            Ok(()) => {}
            Err(_) => break,
        }
    }
    let replaced = !shared.hub.poll_current(&device, poll_gen);
    let stopped = shared
        .stopped
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .load(Ordering::SeqCst);
    if replaced || stopped {
        // Nothing is delivered (and no queue is made) for a poll that was replaced or whose host
        // stopped; the client simply asks again.
        let edits = {
            let (sh, dev) = (shared.clone(), device.clone());
            tokio::task::spawn_blocking(move || {
                sh.store
                    .lan_device_perms(&dev)
                    .ok()
                    .flatten()
                    .is_some_and(|p| p.active && p.allow_edit)
            })
            .await
            .unwrap_or(false)
        };
        return json_resp(
            StatusCode::OK,
            &EventsResponse {
                seq: since,
                resync: false,
                events: vec![LiveEvent::Keepalive],
                perm_epoch: shared.hub.epoch_of(&device),
                control,
                edits,
                sync_seq: None,
                sync_events_seq: None,
            },
        );
    }
    let finished = {
        let (sh, dev) = (shared.clone(), device.clone());
        tokio::task::spawn_blocking(move || finish_poll(&sh, &dev, since)).await
    };
    let fin = match finished {
        Ok(Ok(f)) => f,
        Ok(Err(e)) => return err_resp(e),
        Err(_) => return err_resp(ApiErr::new(StatusCode::INTERNAL_SERVER_ERROR, "internal")),
    };
    let mut events = fin.delivery.events;
    if fin.delivery.resync {
        // Built outside the gate (it may recompute the revision); the body is guarded by the
        // epoch read under the gate, so a permission change since then cuts it.
        let (sh, control, edits) = (shared.clone(), fin.control, fin.edits);
        events = tokio::task::spawn_blocking(move || snapshot(&sh, control, edits))
            .await
            .unwrap_or_default();
    }
    if !shared.cfg.admit_delay.is_zero() {
        tokio::time::sleep(shared.cfg.admit_delay).await;
    }
    if events.is_empty() {
        events.push(LiveEvent::Keepalive);
    }
    let mut resp = EventsResponse {
        seq: fin.delivery.seq,
        resync: fin.delivery.resync,
        events,
        perm_epoch: fin.delivery.perm_epoch,
        control: fin.control,
        edits: fin.edits,
        sync_seq: fin.sync_seq,
        sync_events_seq: fin.sync_events_seq,
    };
    // A response never exceeds the byte budget; what does not fit is dropped and the client
    // is told to resync.
    let body = loop {
        let body = serde_json::to_vec(&resp).unwrap_or_default();
        if body.len() > MAX_EVENTS_BYTES && resp.events.len() > 1 {
            resp.events.pop();
            resp.resync = true;
            continue;
        }
        break body;
    };
    base_builder(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CONTENT_LENGTH, body.len())
        .body(HostBody::Guarded {
            bytes: Some(Bytes::from(body)),
            cancel: fin.flag,
            scopes: vec![(shared.perm_epoch.clone(), fin.epoch)],
        })
        .expect("static response")
}

/// `POST /v2/library/ops`: a paired phone with the edit permission sends account edits.
async fn ops_route(shared: Arc<Shared>, device: String, req: Request<Incoming>) -> Resp {
    // Permission first: a device without it sends nothing the host reads.
    let allowed = {
        let (sh, dev) = (shared.clone(), device.clone());
        tokio::task::spawn_blocking(move || -> Result<(), ApiErr> {
            match sh.store.lan_device_perms(&dev) {
                Ok(Some(p)) if p.active && p.allow_edit => Ok(()),
                Ok(Some(p)) if p.active => Err(ApiErr::new(StatusCode::FORBIDDEN, "edits_off")),
                Ok(_) => Err(ApiErr::new(StatusCode::UNAUTHORIZED, "unauthorized")),
                Err(_) => Err(ApiErr::new(StatusCode::INTERNAL_SERVER_ERROR, "internal")),
            }
        })
        .await
    };
    match allowed {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return err_resp(e),
        Err(_) => return err_resp(ApiErr::new(StatusCode::INTERNAL_SERVER_ERROR, "internal")),
    }
    if !shared
        .hub
        .allow(&device, RateKind::LibraryOpsBatch, Instant::now())
    {
        return err_resp(ApiErr::new(StatusCode::TOO_MANY_REQUESTS, "rate_limited"));
    }
    let Some(_ticket) = take_ticket(&shared, &device, false) else {
        return err_resp(ApiErr::new(StatusCode::TOO_MANY_REQUESTS, "busy"));
    };
    let bytes = match read_body(req, MAX_OPS_BODY).await {
        Ok(b) => b,
        Err(e) => return err_resp(e),
    };
    let Ok(body) = serde_json::from_slice::<OpsRequestBody>(&bytes) else {
        return err_resp(ApiErr::new(StatusCode::BAD_REQUEST, "bad_request"));
    };
    if body.ops.len() > MAX_OPS_PER_BATCH || !is_uuid_like(&body.client_id) {
        return err_resp(ApiErr::new(StatusCode::BAD_REQUEST, "bad_request"));
    }
    // The weight of a batch is its op count: many small batches cost as much as one big one.
    if !shared.hub.allow_n(
        &device,
        RateKind::LibraryOpsCount,
        body.ops.len().max(1),
        Instant::now(),
    ) {
        return err_resp(ApiErr::new(StatusCode::TOO_MANY_REQUESTS, "rate_limited"));
    }
    let work = {
        let sh = shared.clone();
        tokio::task::spawn_blocking(move || -> Result<OpsResponseBody, ApiErr> {
            let env = OpEnv {
                valid_video_id: flowy_ytmusic::is_valid_video_id,
                video_thumbnails: flowy_ytmusic::video_thumbnails,
            };
            // The batch counts itself (in its own transactions). Until the stamp includes it,
            // nobody else may look, or it would be counted as a desktop write once more.
            // A desktop write inside this short window goes out with the batch's own hint.
            let mut last = sh.last_stamp.lock().unwrap_or_else(|e| e.into_inner());
            observe_with(&sh, &mut last);
            let out = sh
                .write_store
                .apply_library_ops(
                    &OpsRequest {
                        device_id: &device,
                        client_id: Some(&body.client_id),
                        acked_through: body.acked_through,
                        ops: &body.ops,
                    },
                    &env,
                )
                .map_err(internal_err)?;
            if let Some(e) = out.error {
                return Err(ops_error(e));
            }
            if changed_library(&out.summary)
                && let Ok(stamp) = sh.store.lan_library_stamp()
            {
                *last = Some(stamp);
            }
            drop(last);
            after_ops(&sh, &out.summary);
            if out.db_failed {
                // What committed before the failure was reported above; the phone replays the
                // rest (the log answers for what was applied).
                return Err(ApiErr::new(StatusCode::INTERNAL_SERVER_ERROR, "internal"));
            }
            let (seq, library_gen) = sh.store.lan_library_seq_gen().map_err(internal_err)?;
            Ok(OpsResponseBody {
                results: out.results,
                device_applied_seq: out.device_applied_seq,
                library_gen,
                account_revision: seq,
            })
        })
        .await
    };
    match work {
        Ok(Ok(r)) => json_resp(StatusCode::OK, &r),
        Ok(Err(e)) => err_resp(e),
        Err(_) => err_resp(ApiErr::new(StatusCode::INTERNAL_SERVER_ERROR, "internal")),
    }
}

/// Event streams of one sync request (a newer phone may know more than this host).
const MAX_SYNC_STREAMS: usize = 8;

/// `POST /v2/sync`: one step of a record sync round. The permission is read before anything of the
/// request, and again inside the transaction that writes ([`flowy_store::Store::sync_hub`]).
async fn sync_route(shared: Arc<Shared>, device: String, req: Request<Incoming>) -> Resp {
    let allowed = {
        let (sh, dev) = (shared.clone(), device.clone());
        tokio::task::spawn_blocking(move || -> Result<(), ApiErr> {
            match sh.store.lan_device_perms(&dev) {
                Ok(Some(p)) if p.active && (p.allow_edit || p.allow_sync) => Ok(()),
                Ok(Some(p)) if p.active => Err(ApiErr::new(StatusCode::FORBIDDEN, "sync_off")),
                Ok(_) => Err(ApiErr::new(StatusCode::UNAUTHORIZED, "unauthorized")),
                Err(_) => Err(ApiErr::new(StatusCode::INTERNAL_SERVER_ERROR, "internal")),
            }
        })
        .await
    };
    match allowed {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return err_resp(e),
        Err(_) => return err_resp(ApiErr::new(StatusCode::INTERNAL_SERVER_ERROR, "internal")),
    }
    if !shared.hub.allow(&device, RateKind::Sync, Instant::now()) {
        return err_resp(ApiErr::new(StatusCode::TOO_MANY_REQUESTS, "rate_limited"));
    }
    let Some(_ticket) = take_ticket(&shared, &device, false) else {
        return err_resp(ApiErr::new(StatusCode::TOO_MANY_REQUESTS, "busy"));
    };
    let bytes = match read_body(req, MAX_SYNC_BODY).await {
        Ok(b) => b,
        Err(e) => return err_resp(e),
    };
    let Ok(body) = serde_json::from_slice::<SyncRequest>(&bytes) else {
        return err_resp(ApiErr::new(StatusCode::BAD_REQUEST, "bad_request"));
    };
    if body.records.len() > MAX_SYNC_RECORDS
        || !is_uuid_like(&body.client_id)
        || !(body.generation.is_empty() || is_uuid_like(&body.generation))
        || body.since.state < 0
        || body.pushed < 0
        || body.upto < body.pushed
        || body.streams.len() > MAX_SYNC_STREAMS
        || body.streams.iter().any(|s| {
            s.events.len() > MAX_SYNC_EVENTS
                || s.since < 0
                || s.pushed < 0
                || s.upto < s.pushed
                || s.mark < 0
        })
    {
        return err_resp(ApiErr::new(StatusCode::BAD_REQUEST, "bad_request"));
    }
    let work = {
        let sh = shared.clone();
        let runtime = tokio::runtime::Handle::current();
        tokio::task::spawn_blocking(move || {
            // The answer carries the library: a permission or a shared folder that moves from
            // here on cuts it.
            let (flag, epochs) = {
                let _gate = sh.gate.lock().unwrap_or_else(|e| e.into_inner());
                (
                    device_flag(&sh, &device),
                    (
                        sh.perm_epoch.load(Ordering::SeqCst),
                        sh.scope_epoch.load(Ordering::SeqCst),
                    ),
                )
            };
            let env = OpEnv {
                valid_video_id: flowy_ytmusic::is_valid_video_id,
                video_thumbnails: flowy_ytmusic::video_thumbnails,
            };
            let out = sh
                .write_store
                .sync_hub(&device, &sh.host_id, &body, &env)
                .map_err(internal_err)?
                .map_err(sync_error)?;
            // Here, not after the wait: a server that stops drops the waiting task, not this work.
            note_sync(&sh, &runtime, device, out.summary);
            if !sh.cfg.admit_delay.is_zero() {
                std::thread::sleep(sh.cfg.admit_delay);
            }
            let body = serde_json::to_vec(&out.response).map_err(internal_err)?;
            Ok::<_, ApiErr>((body, flag, epochs))
        })
        .await
    };
    match work {
        Ok(Ok((body, flag, epochs))) => base_builder(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::CONTENT_LENGTH, body.len())
            .body(HostBody::Guarded {
                bytes: Some(Bytes::from(body)),
                cancel: flag,
                scopes: vec![
                    (shared.perm_epoch.clone(), epochs.0),
                    (shared.scope_epoch.clone(), epochs.1),
                ],
            })
            .expect("static response"),
        Ok(Err(e)) => err_resp(e),
        Err(_) => err_resp(ApiErr::new(StatusCode::INTERNAL_SERVER_ERROR, "internal")),
    }
}

/// What the record sync of one device changed since the desktop last heard of it.
struct SyncEdits {
    summary: LibraryEditSummary,
    first: Instant,
    last: Instant,
}

/// The follow-up work of a sync step (hashing the whole catalog, telling the desktop and every
/// device) is done once per round, not once per step: when the device has been quiet for a
/// moment, or at the latest every few seconds of a long round.
fn note_sync(
    shared: &Arc<Shared>,
    runtime: &tokio::runtime::Handle,
    device: String,
    summary: LibraryEditSummary,
) {
    if !changed_library(&summary)
        && !summary.history_changed
        && summary.deletions_held + summary.history_held == 0
    {
        return;
    }
    let now = Instant::now();
    {
        let mut all = shared.sync_edits.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(e) = all.get_mut(&device) {
            e.last = now;
            e.summary.likes_changed |= summary.likes_changed;
            e.summary.history_changed |= summary.history_changed;
            e.summary.deletions_held += summary.deletions_held;
            e.summary.history_held += summary.history_held;
            // An entry far past its time has lost its task: it gets a new one, and what it holds
            // is still told.
            if e.first.elapsed() < 2 * SYNC_TELL_EVERY {
                return;
            }
            e.first = now;
        } else {
            all.insert(
                device.clone(),
                SyncEdits {
                    summary,
                    first: now,
                    last: now,
                },
            );
        }
    }
    let sh = shared.clone();
    runtime.spawn(async move {
        let summary = loop {
            tokio::time::sleep(SYNC_QUIET / 2).await;
            let mut all = sh.sync_edits.lock().unwrap_or_else(|e| e.into_inner());
            let settled = all.get(&device).is_none_or(|e| {
                e.last.elapsed() >= SYNC_QUIET || e.first.elapsed() >= SYNC_TELL_EVERY
            });
            if settled {
                break all.remove(&device).map(|e| e.summary);
            }
        };
        let Some(summary) = summary else { return };
        let _ = tokio::task::spawn_blocking(move || tell_sync(&sh, &summary)).await;
    });
}

fn tell_sync(shared: &Shared, summary: &LibraryEditSummary) {
    if changed_library(summary) {
        // Counted like a write of the desktop itself: the account revision moves.
        observe_library(shared);
    }
    after_ops(shared, summary);
}

fn sync_error(e: SyncRefused) -> ApiErr {
    match e {
        SyncRefused::Unauthorized => ApiErr::new(StatusCode::UNAUTHORIZED, "unauthorized"),
        SyncRefused::Off => ApiErr::new(StatusCode::FORBIDDEN, "sync_off"),
        SyncRefused::ClientConflict => ApiErr::new(StatusCode::CONFLICT, "client_id_conflict"),
        SyncRefused::ClientMismatch => ApiErr::new(StatusCode::FORBIDDEN, "client_id_mismatch"),
        SyncRefused::NotReady => ApiErr::new(StatusCode::SERVICE_UNAVAILABLE, "busy"),
    }
}

fn changed_library(summary: &LibraryEditSummary) -> bool {
    summary.likes_changed || summary.lists_changed || !summary.playlists_changed.is_empty()
}

/// After a batch (no store lock held): the taste caches are stale, the desktop hears about it,
/// and every device is told the account moved.
fn after_ops(shared: &Shared, summary: &LibraryEditSummary) {
    let changed = changed_library(summary);
    if changed || summary.history_changed {
        shared.store.invalidate_taste();
    }
    if changed {
        shared.kick.notify_one();
    }
    let handler = shared
        .edit_handler
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if let Some(h) = handler
        && (changed
            || summary.destructive.is_some()
            || summary.mass_deleted_lists.is_some()
            || summary.backup_quota_full
            || summary.dropped > 0
            || summary.deletions_held + summary.history_held > 0
            || summary.history_changed)
    {
        h.on_library_edit(summary);
    }
    if changed {
        let account = shared.store.lan_library_seq_gen().ok().map(|(s, _)| s);
        if let Ok(rev) = current_revision(shared, true) {
            shared.hub.push_catalog_with(rev, account);
        }
    }
}

async fn presence_route(shared: Arc<Shared>, device: String, req: Request<Incoming>) -> Resp {
    // Permission first: a device with control off learns nothing and sends nothing.
    let allowed = {
        let (sh, dev) = (shared.clone(), device.clone());
        tokio::task::spawn_blocking(move || permissions(&sh, &dev)).await
    };
    match allowed {
        Ok(Ok((_, true))) => {}
        Ok(Ok((_, false))) => return err_resp(control_off()),
        Ok(Err(e)) => return err_resp(e),
        Err(_) => return err_resp(ApiErr::new(StatusCode::INTERNAL_SERVER_ERROR, "internal")),
    }
    // Budget and reader slot are taken before the body is read: a sender that never finishes
    // its body costs the budget and one of its few slots, not the connection pool.
    if !shared
        .hub
        .allow(&device, RateKind::Presence, Instant::now())
    {
        return err_resp(ApiErr::new(StatusCode::TOO_MANY_REQUESTS, "rate_limited"));
    }
    let Some(_reader) = take_ticket(&shared, &device, false) else {
        return err_resp(ApiErr::new(StatusCode::TOO_MANY_REQUESTS, "busy"));
    };
    let bytes = match read_body(req, MAX_PRESENCE_BYTES).await {
        Ok(b) => b,
        Err(e) => return err_resp(e),
    };
    drop(_reader);
    let Ok(report) = serde_json::from_slice::<PresenceReport>(&bytes) else {
        return err_resp(ApiErr::new(StatusCode::BAD_REQUEST, "bad_request"));
    };
    let report = report.sanitized();
    let stored = {
        let (sh, dev) = (shared.clone(), device.clone());
        tokio::task::spawn_blocking(move || -> Result<(), ApiErr> {
            // Re-checked under the gate together with the store: a control-off that landed
            // since the first check cannot leave a presence behind.
            let _gate = sh.gate.lock().unwrap_or_else(|e| e.into_inner());
            match sh.store.lan_device_permissions(&dev) {
                Ok(Some((true, true))) => {}
                Ok(Some((true, false))) => return Err(control_off()),
                _ => return Err(ApiErr::new(StatusCode::UNAUTHORIZED, "unauthorized")),
            }
            sh.hub
                .set_presence(&dev, report)
                .map_err(|_| ApiErr::new(StatusCode::SERVICE_UNAVAILABLE, "busy"))
        })
        .await
    };
    match stored {
        Ok(Ok(())) => {
            let cb = shared
                .on_presence
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(cb) = cb {
                cb(&device);
            }
            json_resp(StatusCode::OK, &serde_json::json!({ "ok": true }))
        }
        Ok(Err(e)) => err_resp(e),
        Err(_) => err_resp(ApiErr::new(StatusCode::INTERNAL_SERVER_ERROR, "internal")),
    }
}

fn reply(outcome: CmdOutcome) -> Resp {
    json_resp(
        StatusCode::OK,
        &RemoteReply {
            outcome,
            playback_gen: None,
        },
    )
}

/// `POST /v2/remote`. The requester is the authenticated device; a `requester` in the body is
/// discarded. The command is judged again by its execution point (see `remote.rs`).
async fn remote_route(shared: Arc<Shared>, device: String, req: Request<Incoming>) -> Resp {
    let perms = {
        let (sh, dev) = (shared.clone(), device.clone());
        tokio::task::spawn_blocking(move || permissions_with_device_epoch(&sh, &dev)).await
    };
    let (epoch, dev_epoch) = match perms {
        Ok(Ok((epoch, dev_epoch, true))) => (epoch, dev_epoch),
        Ok(Ok((_, _, false))) => return err_resp(control_off()),
        Ok(Err(e)) => return err_resp(e),
        Err(_) => return err_resp(ApiErr::new(StatusCode::INTERNAL_SERVER_ERROR, "internal")),
    };
    let now = Instant::now();
    if !shared.hub.allow(&device, RateKind::Command, now) {
        return err_resp(ApiErr::new(StatusCode::TOO_MANY_REQUESTS, "rate_limited"));
    }
    let Some(_reader) = take_ticket(&shared, &device, false) else {
        return err_resp(ApiErr::new(StatusCode::TOO_MANY_REQUESTS, "busy"));
    };
    let bytes = match read_body(req, MAX_REMOTE_BODY).await {
        Ok(b) => b,
        Err(e) => return err_resp(e),
    };
    drop(_reader);
    let bad = || err_resp(ApiErr::new(StatusCode::BAD_REQUEST, "bad_request"));
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return bad();
    };
    let Some(cmd) = RemoteRequestIn::parse(&value) else {
        return bad();
    };
    // Only the host itself can be the target here; a command for another device goes through
    // the host's own `send_command`.
    if cmd.target != TARGET_HOST {
        return bad();
    }
    match shared.hub.begin_command(&device, &cmd.session, cmd.n) {
        Begin::Replay(o) => return reply(o),
        Begin::Stale => return reply(CmdOutcome::Stale),
        Begin::Run => {}
    }
    let handler = shared
        .handler
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let Some(handler) = handler else {
        shared
            .hub
            .finish_command(&device, &cmd.session, cmd.n, CmdOutcome::TargetOffline);
        return reply(CmdOutcome::TargetOffline);
    };
    let exec = RemoteExec {
        requester: device.clone(),
        op: cmd.op,
        expect_gen: cmd.expect_gen,
        deadline: now + Duration::from_millis(cmd.ttl_ms),
        // Nothing changed since the command was accepted: still allowed. Anything changed: the
        // permission is read again (no gate, no wait).
        permitted: live_permission(&shared, &device, epoch, dev_epoch),
    };
    // No gate, no store lock and no reactor time while the player decides.
    let outcome = tokio::task::spawn_blocking(move || handler.execute(exec))
        .await
        .unwrap_or(CmdOutcome::TargetOffline);
    shared
        .hub
        .finish_command(&device, &cmd.session, cmd.n, outcome);
    reply(outcome)
}

/// The live permission check of a command or handoff a device sent: the host still runs, the
/// device's own control-permission epoch is the one it was accepted under (a control permission
/// switched off and on again in between is a new grant: the old request does not carry over)
/// and the device is still active with control on. Nothing changed since acceptance: still
/// allowed without a store read.
fn live_permission(
    shared: &Arc<Shared>,
    device: &str,
    epoch: u64,
    device_epoch: u64,
) -> Arc<dyn Fn() -> bool + Send + Sync> {
    let (sh, dev) = (shared.clone(), device.to_string());
    Arc::new(move || {
        let stopped = sh
            .stopped
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .load(Ordering::SeqCst);
        if stopped || sh.hub.epoch_of(&dev) != device_epoch {
            return false;
        }
        sh.perm_epoch.load(Ordering::SeqCst) == epoch
            || matches!(
                sh.store.lan_device_permissions(&dev),
                Ok(Some((true, true)))
            )
    })
}

/// `POST /v2/handoff`: a device asks the host to continue its playback. Same gates as
/// `/v2/remote` (control permission, command budget, reader slot, replay window, permission
/// re-read at the execution point), its own body limit and strict payload check.
async fn handoff_route(shared: Arc<Shared>, device: String, req: Request<Incoming>) -> Resp {
    let perms = {
        let (sh, dev) = (shared.clone(), device.clone());
        tokio::task::spawn_blocking(move || permissions_with_device_epoch(&sh, &dev)).await
    };
    let (epoch, dev_epoch) = match perms {
        Ok(Ok((epoch, dev_epoch, true))) => (epoch, dev_epoch),
        Ok(Ok((_, _, false))) => return err_resp(control_off()),
        Ok(Err(e)) => return err_resp(e),
        Err(_) => return err_resp(ApiErr::new(StatusCode::INTERNAL_SERVER_ERROR, "internal")),
    };
    let now = Instant::now();
    if !shared.hub.allow(&device, RateKind::Command, now) {
        return err_resp(ApiErr::new(StatusCode::TOO_MANY_REQUESTS, "rate_limited"));
    }
    let Some(_reader) = take_ticket(&shared, &device, false) else {
        return err_resp(ApiErr::new(StatusCode::TOO_MANY_REQUESTS, "busy"));
    };
    let bytes = match read_body(req, MAX_HANDOFF_BODY).await {
        Ok(b) => b,
        Err(e) => return err_resp(e),
    };
    drop(_reader);
    let bad = || err_resp(ApiErr::new(StatusCode::BAD_REQUEST, "bad_request"));
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return bad();
    };
    let Some(cmd) = HandoffRequestIn::parse(&value) else {
        return bad();
    };
    if cmd.target != TARGET_HOST {
        return bad();
    }
    // Handoffs have their own replay window (see `LiveHub::handoff_window`).
    let window = LiveHub::handoff_window(&cmd.session);
    match shared.hub.begin_command(&device, &window, cmd.n) {
        Begin::Replay(o) => return reply(o),
        Begin::Stale => return reply(CmdOutcome::Stale),
        Begin::Run => {}
    }
    let handler = shared
        .handler
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let Some(handler) = handler else {
        shared
            .hub
            .finish_command(&device, &window, cmd.n, CmdOutcome::TargetOffline);
        return reply(CmdOutcome::TargetOffline);
    };
    let exec = RemoteExec {
        requester: device.clone(),
        op: LanRemoteOp::Play,
        expect_gen: None,
        deadline: now + Duration::from_millis(cmd.ttl_ms),
        permitted: live_permission(&shared, &device, epoch, dev_epoch),
    };
    let payload = cmd.payload;
    let outcome = tokio::task::spawn_blocking(move || handler.handoff(exec, payload))
        .await
        .unwrap_or(CmdOutcome::TargetOffline);
    shared.hub.finish_command(&device, &window, cmd.n, outcome);
    reply(outcome)
}

/// `POST /v2/handoff/result`: the device says what it did with a handoff this host sent it. The
/// answer is bound to the handoff's session and number and to the authenticated device; only a
/// pending handoff of that device takes it, once.
async fn handoff_result_route(shared: Arc<Shared>, device: String, req: Request<Incoming>) -> Resp {
    let allowed = {
        let (sh, dev) = (shared.clone(), device.clone());
        tokio::task::spawn_blocking(move || permissions(&sh, &dev)).await
    };
    match allowed {
        Ok(Ok((_, true))) => {}
        Ok(Ok((_, false))) => return err_resp(control_off()),
        Ok(Err(e)) => return err_resp(e),
        Err(_) => return err_resp(ApiErr::new(StatusCode::INTERNAL_SERVER_ERROR, "internal")),
    }
    if !shared.hub.allow(&device, RateKind::Command, Instant::now()) {
        return err_resp(ApiErr::new(StatusCode::TOO_MANY_REQUESTS, "rate_limited"));
    }
    let Some(_reader) = take_ticket(&shared, &device, false) else {
        return err_resp(ApiErr::new(StatusCode::TOO_MANY_REQUESTS, "busy"));
    };
    let bytes = match read_body(req, crate::wire::MAX_HANDOFF_RESULT_BODY).await {
        Ok(b) => b,
        Err(e) => return err_resp(e),
    };
    drop(_reader);
    let bad = || err_resp(ApiErr::new(StatusCode::BAD_REQUEST, "bad_request"));
    let Ok(res) = serde_json::from_slice::<crate::wire::HandoffResult>(&bytes) else {
        return bad();
    };
    if !res.valid() || res.session != shared.cmd_session {
        return bad();
    }
    // Bound under the hub's lock to the handoff's session and number, its delivery, the
    // device's current permission epoch and the answer window (a revoke or a control change
    // since the handoff was queued voids it).
    let recorded =
        shared
            .hub
            .record_handoff_result(&device, &res.session, res.n, res.outcome, Instant::now());
    json_resp(StatusCode::OK, &serde_json::json!({ "ok": recorded }))
}

/// Notices library writes (whoever made them: UI, MCP, import, sync) and tells the connected
/// devices when the catalog really changed. Only works while a device is connected. Cheap
/// first (the store's change counter, then a fingerprint of the catalog tables), the real
/// revision only after the writes settled.
async fn watch_library(shared: Arc<Shared>, mut shutdown: watch::Receiver<bool>) {
    #[derive(Default, Clone)]
    struct Watch {
        changes: u64,
        stamp: Option<u64>,
        rev: Option<i64>,
        primed: bool,
    }
    fn detect(sh: &Shared, mut w: Watch, forced: bool) -> (Watch, bool) {
        if !w.primed {
            w.changes = sh.store.lan_total_changes();
            w.stamp = sh.store.lan_library_stamp().ok();
            let _ = sh.write_store.sync_release_private();
            // The first look after the host started counts as a change of the account.
            observe_library(sh);
            w.rev = current_revision(sh, true).ok();
            w.primed = true;
            return (w, false);
        }
        let mut check = forced;
        let changes = sh.store.lan_total_changes();
        if changes != w.changes {
            w.changes = changes;
            if let Ok(st) = sh.store.lan_library_stamp()
                && Some(st) != w.stamp
            {
                w.stamp = Some(st);
                check = true;
            }
        }
        (w, check)
    }
    fn recompute(sh: &Shared, mut w: Watch) -> (Watch, Option<i64>) {
        // Files that can be shared now (a folder, a drive that is back): their likes go out.
        let _ = sh.write_store.sync_release_private();
        *sh.revision.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let Ok(rev) = current_revision(sh, true) else {
            return (w, None);
        };
        let moved = w.rev != Some(rev);
        w.rev = Some(rev);
        (w, moved.then_some(rev))
    }
    // Baseline first: what was there when the host started is not a change.
    let sh = shared.clone();
    let Ok((mut w, _)) =
        tokio::task::spawn_blocking(move || detect(&sh, Watch::default(), false)).await
    else {
        return;
    };
    loop {
        let forced = tokio::select! {
            _ = shutdown.changed() => return,
            _ = shared.kick.notified() => true,
            _ = tokio::time::sleep(WATCH_EVERY) => false,
        };
        if !forced
            && !shared
                .hub
                .anyone_polled_within(WATCH_WHILE_POLLED, Instant::now())
        {
            continue;
        }
        let sh = shared.clone();
        let Ok((next, changed)) = tokio::task::spawn_blocking(move || detect(&sh, w, forced)).await
        else {
            return;
        };
        w = next;
        if !changed {
            continue;
        }
        // Let a burst of writes settle, then look at the real revision once.
        tokio::time::sleep(WATCH_DEBOUNCE).await;
        let sh = shared.clone();
        let Ok((next, moved, account)) = tokio::task::spawn_blocking(move || {
            let before = sh.store.lan_library_seq_gen().ok().map(|(s, _)| s);
            let after = observe_library(&sh);
            let (w, moved) = recompute(&sh, w);
            (w, moved, (after != before).then_some(after).flatten())
        })
        .await
        else {
            return;
        };
        w = next;
        // One hint per settled burst: the published revision and/or the account counter moved.
        if (moved.is_some() || account.is_some())
            && let Some(rev) = w.rev
        {
            let seq = account.or_else(|| shared.store.lan_library_seq_gen().ok().map(|s| s.0));
            shared.hub.push_catalog_with(rev, seq);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Audio

/// What a Range request asks for, against a file of `len` bytes.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RangePlan {
    /// No usable Range (or `If-Range` did not match): the whole file, status 200.
    Full,
    /// Inclusive byte range, status 206.
    Partial(u64, u64),
    /// Status 416.
    Unsatisfiable,
}

/// Interprets `Range` and `If-Range` (single range only; several ranges are refused).
pub(crate) fn plan_range(
    range: Option<&str>,
    if_range: Option<&str>,
    etag: &str,
    len: u64,
) -> RangePlan {
    let Some(range) = range else {
        return RangePlan::Full;
    };
    // `If-Range` compares an entity tag strongly; anything else means the whole file.
    if let Some(cond) = if_range
        && cond.trim() != etag
    {
        return RangePlan::Full;
    }
    let Some(spec) = range.trim().strip_prefix("bytes=") else {
        return RangePlan::Full;
    };
    if spec.contains(',') {
        return RangePlan::Unsatisfiable;
    }
    let Some((a, b)) = spec.trim().split_once('-') else {
        return RangePlan::Full;
    };
    let (a, b) = (a.trim(), b.trim());
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit());
    if a.is_empty() {
        // Suffix range: the last `n` bytes.
        if !digits(b) {
            return RangePlan::Full;
        }
        let Ok(n) = b.parse::<u64>() else {
            return RangePlan::Unsatisfiable;
        };
        if n == 0 || len == 0 {
            return RangePlan::Unsatisfiable;
        }
        return RangePlan::Partial(len.saturating_sub(n), len - 1);
    }
    if !digits(a) || !(b.is_empty() || digits(b)) {
        return RangePlan::Full;
    }
    let Ok(start) = a.parse::<u64>() else {
        return RangePlan::Unsatisfiable;
    };
    let end = if b.is_empty() {
        u64::MAX
    } else {
        b.parse::<u64>().unwrap_or(u64::MAX)
    };
    if end < start {
        // Syntactically invalid: ignore the header.
        return RangePlan::Full;
    }
    if start >= len {
        return RangePlan::Unsatisfiable;
    }
    RangePlan::Partial(start, end.min(len - 1))
}

struct StreamGuard {
    shared: Arc<Shared>,
    device: String,
    _permit: OwnedSemaphorePermit,
}

impl Drop for StreamGuard {
    fn drop(&mut self) {
        let mut counts = self
            .shared
            .stream_counts
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(n) = counts.get_mut(&self.device) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                counts.remove(&self.device);
            }
        }
    }
}

fn admit_stream(shared: &Arc<Shared>, device: &str) -> Result<StreamGuard, ApiErr> {
    let mut counts = shared
        .stream_counts
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if counts.get(device).copied().unwrap_or(0) >= MAX_STREAMS_PER_DEVICE {
        return Err(ApiErr::new(
            StatusCode::TOO_MANY_REQUESTS,
            "too_many_streams",
        ));
    }
    let permit = shared
        .media_slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| ApiErr::new(StatusCode::SERVICE_UNAVAILABLE, "busy"))?;
    *counts.entry(device.to_string()).or_insert(0) += 1;
    Ok(StreamGuard {
        shared: shared.clone(),
        device: device.to_string(),
        _permit: permit,
    })
}

fn device_flag(shared: &Shared, device: &str) -> Arc<AtomicBool> {
    shared
        .cancel
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(device.to_string())
        .or_insert_with(|| Arc::new(AtomicBool::new(false)))
        .clone()
}

struct OpenedAudio {
    /// The catalog row with the size and mtime of the file as it is now.
    live: LocalTrackRecord,
    file: File,
    len: u64,
    etag: String,
}

fn open_audio(shared: &Shared, id: &str) -> Result<OpenedAudio, ApiErr> {
    let rec = shared
        .store
        .lan_published_track(id)
        .map_err(internal_err)?
        .ok_or_else(|| ApiErr::new(StatusCode::NOT_FOUND, "not_found"))?;
    let opened = shared.library.open_track(id).map_err(|e| match e {
        LocalError::UnknownTrack | LocalError::Unavailable => {
            ApiErr::new(StatusCode::NOT_FOUND, "not_found")
        }
        _ => ApiErr::new(StatusCode::INTERNAL_SERVER_ERROR, "internal"),
    })?;
    // The revision is derived from the file that is open right now. When it differs from the
    // catalog's, the new ETag is what the client gets (its If-Range no longer matches) and the
    // catalog is announced as stale (once per change).
    let mut live = rec.clone();
    live.size_bytes = opened.len;
    live.mtime_ms = opened.mtime_ms;
    // The file key comes from the handle that will be served, never from the catalog row.
    live.native_file_key = opened.file_key.clone();
    let etag = format!("\"{}\"", media_rev(&live));
    if media_rev(&live) != media_rev(&rec) {
        let key = format!("{id}:{etag}");
        let fresh = shared
            .stale_marked
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key);
        if fresh {
            *shared.revision.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
    } else {
        // Back in step with the catalog (rescanned or restored): no longer stale.
        let prefix = format!("{id}:");
        let mut marked = shared
            .stale_marked
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if marked.iter().any(|k| k.starts_with(&prefix)) {
            marked.retain(|k| !k.starts_with(&prefix));
            drop(marked);
            *shared.revision.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
    }
    Ok(OpenedAudio {
        len: opened.len,
        file: opened.file,
        live,
        etag,
    })
}

/// Everything that must hold at the moment a response starts, checked under the gate: the
/// device is still active, the track is still published, and (for a body) a stream slot is
/// registered in the device's cancellation set. A revoke is serialized with this.
/// An admitted request: the permit it takes (if any) and its cancellation flag.
type Admitted = (Option<StreamGuard>, Arc<AtomicBool>);

fn admit(
    shared: &Arc<Shared>,
    device: &str,
    track_id: &str,
    stream: bool,
    reuse: bool,
) -> Result<Option<Admitted>, ApiErr> {
    let _gate = shared.gate.lock().unwrap_or_else(|e| e.into_inner());
    if !shared.store.lan_device_active(device).unwrap_or(false) {
        return Err(ApiErr::new(StatusCode::UNAUTHORIZED, "unauthorized"));
    }
    if shared
        .store
        .lan_published_track(track_id)
        .map_err(internal_err)?
        .is_none()
    {
        return Err(ApiErr::new(StatusCode::NOT_FOUND, "not_found"));
    }
    if !stream {
        return Ok(None);
    }
    // A connection that already holds this device's permit keeps using it.
    let guard = if reuse {
        None
    } else {
        Some(admit_stream(shared, device)?)
    };
    Ok(Some((guard, device_flag(shared, device))))
}

async fn audio_route(
    shared: Arc<Shared>,
    device: String,
    id: String,
    req: Request<Incoming>,
    slot: ConnSlot,
) -> Resp {
    let head = req.method() == Method::HEAD;
    // A permit held for another device on this connection goes back first.
    let reuse = {
        let mut held = slot.lock().unwrap_or_else(|e| e.into_inner());
        if held.as_ref().is_some_and(|(d, _)| *d != device) {
            held.take();
        }
        held.is_some()
    };
    let work = {
        let (sh, dev) = (shared.clone(), device.clone());
        tokio::task::spawn_blocking(move || {
            let opened = open_audio(&sh, &id)?;
            if !sh.cfg.admit_delay.is_zero() {
                std::thread::sleep(sh.cfg.admit_delay);
            }
            let admitted = admit(&sh, &dev, &id, !head, reuse)?;
            Ok::<_, ApiErr>((opened, admitted))
        })
        .await
    };
    let (opened, admitted) = match work {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => {
            if e.status == StatusCode::UNAUTHORIZED {
                // A revoked device keeps nothing on this connection.
                slot.lock().unwrap_or_else(|e| e.into_inner()).take();
            }
            return err_resp(e);
        }
        Err(_) => return err_resp(ApiErr::new(StatusCode::INTERNAL_SERVER_ERROR, "internal")),
    };
    let OpenedAudio {
        live,
        mut file,
        len,
        etag,
    } = opened;
    let header_str = |name: header::HeaderName| {
        req.headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    };
    let plan = plan_range(
        header_str(header::RANGE).as_deref(),
        header_str(header::IF_RANGE).as_deref(),
        &etag,
        len,
    );
    let mime = audio_mime(&live.container);
    let common = |status: StatusCode| {
        base_builder(status)
            .header(header::ACCEPT_RANGES, "bytes")
            .header(header::ETAG, etag.as_str())
            .header(header::CONTENT_TYPE, mime)
            .header(header::CACHE_CONTROL, "private, no-store")
    };
    let (status, start, count) = match plan {
        RangePlan::Unsatisfiable => {
            return base_builder(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(header::CONTENT_RANGE, format!("bytes */{len}"))
                .header(header::ACCEPT_RANGES, "bytes")
                .header(header::ETAG, etag.as_str())
                .header(header::CONTENT_LENGTH, 0)
                .body(HostBody::Empty)
                .expect("static response");
        }
        RangePlan::Full => (StatusCode::OK, 0, len),
        RangePlan::Partial(a, b) => (StatusCode::PARTIAL_CONTENT, a, b - a + 1),
    };
    let mut builder = common(status).header(header::CONTENT_LENGTH, count);
    if status == StatusCode::PARTIAL_CONTENT {
        builder = builder.header(
            header::CONTENT_RANGE,
            format!("bytes {start}-{}/{len}", start + count - 1),
        );
    }
    let Some((guard, device_cancel)) = admitted else {
        return builder.body(HostBody::Empty).expect("static response");
    };
    if count == 0 {
        return builder.body(HostBody::Empty).expect("static response");
    }
    let (tx, rx) = mpsc::channel::<io::Result<Bytes>>(2);
    let cancel = [
        device_cancel,
        shared
            .stopped
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone(),
    ];
    let stall = shared.cfg.stall_timeout;
    tokio::task::spawn_blocking(move || {
        if file.seek(SeekFrom::Start(start)).is_err() {
            let _ = tx.try_send(Err(io::Error::other("seek")));
            return;
        }
        pump_reader(file, count, &tx, &cancel, stall);
    });
    // The first audio response of the connection takes the permit and keeps it until close.
    if let Some(g) = guard {
        *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some((device, g));
    }
    // The connection ends with the media response: its stream permit is released as soon as
    // the response is done (or the connection drops), never held by an idle keep-alive.
    builder
        .header(header::CONNECTION, "close")
        .body(HostBody::stream(rx, None))
        .expect("static response")
}

// ---------------------------------------------------------------------------------------------
// Cover

type CoverOut = (Vec<u8>, String, Arc<AtomicBool>, u64);

async fn cover_route(shared: Arc<Shared>, device: String, id: String) -> Resp {
    let scope_epoch = shared.scope_epoch.clone();
    let work = tokio::task::spawn_blocking(move || -> Result<CoverOut, ApiErr> {
        let not_found = || ApiErr::new(StatusCode::NOT_FOUND, "not_found");
        let rec = shared
            .store
            .lan_published_track(&id)
            .map_err(internal_err)?
            .ok_or_else(not_found)?;
        let key = rec.cover_key.ok_or_else(not_found)?;
        let path = shared.library.cover_file(&key).ok_or_else(not_found)?;
        let mut f = File::open(path).map_err(|_| not_found())?;
        let mut data = Vec::new();
        (&mut f)
            .take(MAX_COVER_BYTES + 1)
            .read_to_end(&mut data)
            .map_err(internal_err)?;
        if data.len() as u64 > MAX_COVER_BYTES {
            return Err(not_found());
        }
        let mime = shared
            .store
            .local_artwork(&key)
            .map_err(internal_err)?
            .map(|a| a.mime)
            .filter(|m| matches!(m.as_str(), "image/jpeg" | "image/png" | "image/webp"))
            .unwrap_or_else(|| "application/octet-stream".to_string());
        // The last check comes after the bytes are read and registers the cut-off flag.
        let (flag, epoch) = ensure_active(&shared, &device, Some(&id))?;
        if !shared.cfg.admit_delay.is_zero() {
            std::thread::sleep(shared.cfg.admit_delay);
        }
        Ok((data, mime, flag, epoch))
    })
    .await;
    match work {
        Ok(Ok((data, mime, flag, epoch))) => base_builder(StatusCode::OK)
            .header(header::CONTENT_TYPE, mime)
            .header(header::CONTENT_LENGTH, data.len())
            .header(header::CACHE_CONTROL, "private, max-age=3600")
            .body(HostBody::Guarded {
                bytes: Some(Bytes::from(data)),
                cancel: flag,
                scopes: vec![(scope_epoch, epoch)],
            })
            .expect("static response"),
        Ok(Err(e)) => err_resp(e),
        Err(_) => err_resp(ApiErr::new(StatusCode::INTERNAL_SERVER_ERROR, "internal")),
    }
}

#[cfg(test)]
mod tests {

    use super::*;

    const E: &str = "\"abc\"";

    #[test]
    fn range_boundaries() {
        // 10-byte file.
        assert_eq!(plan_range(None, None, E, 10), RangePlan::Full);
        assert_eq!(
            plan_range(Some("bytes=0-0"), None, E, 10),
            RangePlan::Partial(0, 0)
        );
        assert_eq!(
            plan_range(Some("bytes=9-9"), None, E, 10),
            RangePlan::Partial(9, 9)
        );
        assert_eq!(
            plan_range(Some("bytes=0-"), None, E, 10),
            RangePlan::Partial(0, 9)
        );
        assert_eq!(
            plan_range(Some("bytes=5-999"), None, E, 10),
            RangePlan::Partial(5, 9)
        );
        assert_eq!(
            plan_range(Some("bytes=-3"), None, E, 10),
            RangePlan::Partial(7, 9)
        );
        assert_eq!(
            plan_range(Some("bytes=-99"), None, E, 10),
            RangePlan::Partial(0, 9)
        );
        assert_eq!(
            plan_range(Some("bytes=10-"), None, E, 10),
            RangePlan::Unsatisfiable
        );
        assert_eq!(
            plan_range(Some("bytes=10-12"), None, E, 10),
            RangePlan::Unsatisfiable
        );
        assert_eq!(
            plan_range(Some("bytes=-0"), None, E, 10),
            RangePlan::Unsatisfiable
        );
        assert_eq!(
            plan_range(Some("bytes=0-1,3-4"), None, E, 10),
            RangePlan::Unsatisfiable
        );
        assert_eq!(
            plan_range(Some("bytes=0-"), None, E, 0),
            RangePlan::Unsatisfiable
        );
        // Garbage is ignored, not an error.
        assert_eq!(plan_range(Some("bytes=a-b"), None, E, 10), RangePlan::Full);
        assert_eq!(plan_range(Some("bytes=5-2"), None, E, 10), RangePlan::Full);
        assert_eq!(plan_range(Some("items=0-1"), None, E, 10), RangePlan::Full);
    }

    #[test]
    fn if_range_must_match_the_etag() {
        assert_eq!(
            plan_range(Some("bytes=2-3"), Some(E), E, 10),
            RangePlan::Partial(2, 3)
        );
        assert_eq!(
            plan_range(Some("bytes=2-3"), Some("\"other\""), E, 10),
            RangePlan::Full
        );
    }

    #[test]
    fn cursors_round_trip_and_reject_junk() {
        let t = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa".to_string();
        for s in [
            Section::Tracks(None),
            Section::Tracks(Some(t)),
            Section::Rest(0),
            Section::Rest(250),
        ] {
            assert_eq!(parse_cursor(&encode_cursor(7, &s)), Some((7, s)));
        }
        for bad in [
            "",
            "v2.1.t.",
            "v1.x.t.",
            "v1.1.q.1",
            "v1.1.t.../..",
            "v1.1.r.-1",
            "v1.1.r.1.2",
        ] {
            assert!(parse_cursor(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn queries_are_checked() {
        assert!(parse_query(Some("since=3&limit=500")).is_ok_and(|q| q.limit == MAX_PAGE));
        assert!(parse_query(Some("limit=abc")).is_err());
        assert!(parse_query(Some("cursor=a/b")).is_err());
        assert!(parse_query(None).is_ok_and(|q| q.limit == DEFAULT_PAGE));
    }

    /// The device a pairing registered stays only if the response carrying its token was
    /// handed to the connection; a body dropped before that removes the device again.
    #[test]
    fn the_pair_guard_removes_the_device_unless_the_token_was_handed_over() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory().unwrap();
        let lib = LocalLibrary::new(store.clone(), dir.path().join("covers"));
        let host = LanHost::new(
            store.clone(),
            lib,
            dir.path().join("h"),
            Arc::new(crate::FixedApprover(true)),
            HostConfig::default(),
        )
        .unwrap();
        let make = |id: &str| {
            store.lan_add_device(id, "T", &[7u8; 32]).unwrap();
            HostBody::Held {
                bytes: Some(Bytes::from_static(b"{}")),
                hold: Some(Box::new(PairGuard {
                    shared: host.shared.clone(),
                    device_id: id.to_string(),
                    slot: Arc::new(PairSlot::default()),
                    armed: true,
                })),
            }
        };
        // Dropped before anything was sent (stop / connection closed).
        drop(make("d-dropped"));
        assert!(!store.lan_device_active("d-dropped").unwrap());
        assert!(store.lan_devices().unwrap().is_empty());
        // The frame was taken by the connection: the device stays.
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        rt.block_on(async {
            let mut body = make("d-sent");
            let frame = body.frame().await.unwrap().unwrap();
            assert_eq!(frame.into_data().unwrap().as_ref(), b"{}");
            drop(body);
        });
        assert!(store.lan_device_active("d-sent").unwrap());
    }
}
