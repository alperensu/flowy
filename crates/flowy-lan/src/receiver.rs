//! The receiver: pairing with a host, refreshing the read-only mirror of its published library
//! (staged, then activated atomically) and explicit offline downloads.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use flowy_plugin_api::{AlbumRef, ArtistRef, Track};
use flowy_store::{
    LanEntry, LanHostRecord, LanOfflineRow, LanReserve, MirrorPlaylist, MirrorTrack,
    OFFLINE_COMPLETE, OFFLINE_PARTIAL, Store, is_uuid_like, split_lan_track_id,
};

use crate::client::{Endpoint, LanClient, LanError};
use crate::token::TokenStore;
use crate::wire::{
    CAP_SYNC_RECORDS, CatalogRow, HelloResponse, MAX_OPS_PER_BATCH, MAX_PACK_BYTES, MAX_PAGE,
    OpsRequestBody, PairingString, is_private_lan_ipv4,
};

/// Limits on what a host may put in the mirror (a hostile host must not fill the disk).
pub const MAX_MIRROR_TRACKS: u64 = 500_000;
pub const MAX_MIRROR_ROWS: u64 = 2_000_000;
/// Most liked entries kept per host and entries kept per playlist (rows past them are dropped
/// while staging; the store's reads use the same constants, so even an older, larger snapshot
/// is never read whole).
pub const MAX_MIRROR_LIKES: usize = Store::MAX_MIRROR_LIKES;
pub const MAX_MIRROR_LIST_ENTRIES: usize = Store::MAX_MIRROR_LIST_ENTRIES;
/// Most playlists a mirror may hold.
const MAX_PLAYLISTS: usize = 10_000;
pub const MAX_OFFLINE_TRACK_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Default room for offline copies.
pub const DEFAULT_OFFLINE_QUOTA: u64 = 20 * 1024 * 1024 * 1024;

const PART_SUFFIX: &str = ".part";
const AUDIO_SUFFIX: &str = ".audio";

#[derive(Debug, Clone)]
pub struct ReceiverConfig {
    /// Total bytes the offline copies may take.
    pub offline_quota: u64,
    /// Timeout of a whole offline download request.
    pub download_timeout: Duration,
    /// Product: false. Only private LAN IPv4 hosts are ever contacted; tests on 127.0.0.1 set
    /// this.
    pub allow_loopback: bool,
}

impl Default for ReceiverConfig {
    fn default() -> Self {
        Self {
            offline_quota: DEFAULT_OFFLINE_QUOTA,
            download_timeout: Duration::from_secs(60 * 60),
            allow_loopback: false,
        }
    }
}

/// "Vazgeç" for a running [`LanReceiver::pair_cancellable`]. Cancelling waits for a commit that
/// is already writing, so the pairing is then either complete or not stored at all.
#[derive(Debug, Clone, Default)]
pub struct PairCancel(Arc<Mutex<bool>>);

impl PairCancel {
    pub fn cancel(&self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
    }

    pub fn is_cancelled(&self) -> bool {
        *self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// What a refresh did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefreshReport {
    pub revision: i64,
    /// The host reported no change; the active mirror was kept.
    pub unchanged: bool,
    pub tracks: u64,
    pub playlists: u64,
    /// Account refresh: playlists whose entries were copied from the old mirror instead of
    /// being sent again (an incremental refresh).
    pub copied_lists: u64,
    /// Rows the refresh received from the host.
    pub rows: u64,
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0))
}

/// What a snapshot is staged from.
#[derive(Clone, Copy)]
struct StageScope {
    /// The account scope (else the published one).
    account: bool,
    /// Like rows are kept (false: record sync carries them).
    likes: bool,
}

/// What staging a snapshot found.
struct StageStats {
    tracks: u64,
    playlists: u64,
    rows: u64,
    copied: u64,
}

/// An incremental account refresh: what the host was told and where the copies come from.
struct IncCtx {
    /// The `scan` token sent as `inc` on every page.
    token: String,
    /// Playlists last touched before this (host seconds) come as headers only.
    since_at: i64,
    /// The active snapshot the untouched lists are copied from.
    old: i64,
    generation: String,
}

/// What a hello told about the shared account.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HelloOutcome {
    /// The host lets this phone edit.
    pub edits: bool,
    /// The host is this phone's account home.
    pub is_home: bool,
    /// Paused ops went back to pending.
    pub resumed: usize,
    /// Waiting ops were paused (edits turned off).
    pub paused: usize,
    /// The account mirror is out of date (new scope, newer counter or another generation).
    pub refresh_needed: bool,
}

/// What one `flush_outbox` did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FlushReport {
    pub sent: usize,
    pub acked: usize,
    pub dropped: usize,
    pub failed: usize,
    pub paused: usize,
    /// The account mirror was refreshed at the end of the cycle.
    pub refreshed: bool,
}

/// What one [`LanReceiver::sync_round`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SyncReport {
    /// The likes shown on this phone changed.
    pub changed: bool,
    /// The first merge finished: from now on the likes come by records.
    pub merged_now: bool,
    /// The listening history or the statistics of this phone changed.
    pub history: bool,
    /// Deletions of the computer that wait for the user's answer.
    pub held: usize,
    /// The computer cleared its history or statistics, or removed much of it: the user is asked.
    pub history_held: usize,
    /// The round broke off (network, refused) after it had already changed something: what is
    /// above still counts, the rest is tried again later.
    pub broke_off: bool,
    /// The round was cut because it got too long; it goes on at once with the next one.
    pub more: bool,
    /// With `more`: the last steps moved nothing in either direction. The next round waits.
    pub stalled: bool,
    /// Listening events that were put into requests.
    pub events_sent: usize,
}

/// Steps of one round at most: the host lock is free again after that ([`SyncReport::more`]).
const MAX_SYNC_STEPS: usize = 2000;
/// The likes are done and only listening events are left: a first transfer of years of history
/// takes several rounds, so a refresh of the catalog or an edit never waits for all of it.
const MAX_EVENT_STEPS: usize = 25;
/// Steps in a row that carry nothing. A computer that keeps promising more is asked again later.
const MAX_IDLE_STEPS: usize = 20;

/// Written into the capabilities of a computer that has no `/v2` at all (updated back to an old
/// version): not empty, so it is told apart from "never asked".
const CAP_NONE: &str = "v1";

/// Offline downloads in flight, by (host, track), with their "removed" flags.
type DownloadMap = Arc<Mutex<HashMap<(String, String), Arc<AtomicBool>>>>;

pub struct LanReceiver {
    store: Store,
    tokens: Arc<dyn TokenStore>,
    offline_dir: PathBuf,
    cfg: ReceiverConfig,
    /// One refresh per host at a time.
    refreshing: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    /// Offline downloads in flight: one writer per track. The flag is set when the copy is
    /// removed (or the host forgotten) so the writer stops and cleans up.
    downloading: DownloadMap,
}

/// Holds the single-writer slot of one track's download until dropped.
struct DownloadSlot {
    key: (String, String),
    removed: Arc<AtomicBool>,
    map: DownloadMap,
}

impl Drop for DownloadSlot {
    fn drop(&mut self) {
        self.map
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.key);
    }
}

fn endpoint_of(h: &LanHostRecord) -> Result<Endpoint, LanError> {
    let address: IpAddr = h
        .address
        .parse()
        .map_err(|_| LanError::Other("kayıtlı adres geçersiz".into()))?;
    Ok(Endpoint {
        address,
        port: h.port,
        fingerprint: h.fingerprint.clone(),
    })
}

fn other(e: impl std::fmt::Display) -> LanError {
    LanError::Other(e.to_string())
}

impl LanReceiver {
    pub fn new(
        store: Store,
        tokens: Arc<dyn TokenStore>,
        offline_dir: impl Into<PathBuf>,
        cfg: ReceiverConfig,
    ) -> Self {
        Self {
            store,
            tokens,
            offline_dir: offline_dir.into(),
            cfg,
            refreshing: Mutex::default(),
            downloading: Arc::default(),
        }
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn offline_dir(&self) -> &Path {
        &self.offline_dir
    }

    // ----- pairing -----

    /// Pairs with the host described by a `flowy-pair:v1:...` string. The connection is made
    /// only to the fingerprint in the string; the host then waits for its owner's approval.
    pub fn pair(&self, pairing: &str, device_label: &str) -> Result<LanHostRecord, LanError> {
        self.pair_cancellable(pairing, device_label, &PairCancel::default())
    }

    /// Only private LAN IPv4 addresses are contacted (loopback only when configured for tests).
    fn check_address(&self, ip: IpAddr) -> Result<(), LanError> {
        let ok = match ip {
            IpAddr::V4(v4) => {
                is_private_lan_ipv4(v4) || (self.cfg.allow_loopback && v4.is_loopback())
            }
            IpAddr::V6(_) => false,
        };
        if ok {
            Ok(())
        } else {
            Err(LanError::Other(
                "yalnız yerel ağ adresleri kullanılabilir".into(),
            ))
        }
    }

    /// [`LanReceiver::pair`] that can be given up: when `cancel` is set (the user pressed
    /// "Vazgeç") a late approval is discarded. The cancel check and the token + host row
    /// writes happen under one lock (the one `PairCancel::cancel` takes), so a pairing either
    /// stores both or neither; a cancel never deletes the token of an existing connection.
    pub fn pair_cancellable(
        &self,
        pairing: &str,
        device_label: &str,
        cancel: &PairCancel,
    ) -> Result<LanHostRecord, LanError> {
        let p = PairingString::parse(pairing)
            .ok_or_else(|| LanError::Other("eşleşme kodu okunamadı".into()))?;
        self.check_address(IpAddr::V4(p.address))?;
        let endpoint = Endpoint {
            address: IpAddr::V4(p.address),
            port: p.port,
            fingerprint: p.fingerprint.clone(),
        };
        // Pairing takes the host's refresh lock: a refresh that started with the old pairing
        // finishes (and cannot activate afterwards, see `lan_mirror_activate`) before the new
        // identity is written.
        let lock = self.host_lock(&p.host_id);
        let _one_at_a_time = lock.lock().unwrap_or_else(|e| e.into_inner());
        let client = LanClient::new(&endpoint, None)?;
        let client_id = self.store.lan_client_id(&p.host_id).map_err(other)?;
        let resp = client.pair_with(&p.code, device_label, Some(&client_id))?;
        if resp.host_id != p.host_id {
            return Err(LanError::Protocol("cihaz kimliği eşleşmedi".into()));
        }
        if !is_uuid_like(&resp.host_id) || resp.token.is_empty() || resp.token.len() > 128 {
            return Err(LanError::Protocol("geçersiz eşleşme yanıtı".into()));
        }
        let label: String = resp
            .host_label
            .chars()
            .filter(|c| !c.is_control())
            .take(48)
            .collect();
        let record = LanHostRecord {
            host_id: resp.host_id,
            label: if label.trim().is_empty() {
                "Flowy".into()
            } else {
                label
            },
            address: p.address.to_string(),
            port: p.port,
            fingerprint: p.fingerprint,
            device_id: resp.device_id,
            paired_at: 0,
            active_snapshot: None,
            catalog_revision: 0,
            refreshed_at: None,
            stale: false,
        };
        // Commit: check, token and host row under the cancel lock.
        let gate = cancel.0.lock().unwrap_or_else(|e| e.into_inner());
        if *gate {
            return Err(LanError::Cancelled);
        }
        let previous = self.tokens.get(&record.host_id).ok().flatten();
        let token = resp.token.clone();
        self.tokens.set(&record.host_id, &token).map_err(other)?;
        if let Err(e) = self.store.lan_host_put(&record) {
            // Put the old token back (or remove the new one if there was none).
            match previous {
                Some(old) => {
                    let _ = self.tokens.set(&record.host_id, &old);
                }
                None => {
                    let _ = self.tokens.delete(&record.host_id);
                }
            }
            return Err(other(e));
        }
        drop(gate);
        self.store
            .lan_host(&record.host_id)
            .map_err(other)?
            .ok_or_else(|| LanError::Other("eşleşme kaydedilemedi".into()))
    }

    /// The per-host lock shared by refresh and (re)pairing.
    fn host_lock(&self, host_id: &str) -> Arc<Mutex<()>> {
        self.refreshing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(host_id.to_string())
            .or_default()
            .clone()
    }

    pub fn hosts(&self) -> anyhow::Result<Vec<LanHostRecord>> {
        self.store.lan_hosts()
    }

    /// Changes where a paired host is reached; the pinned certificate stays.
    pub fn set_endpoint(&self, host_id: &str, address: IpAddr, port: u16) -> anyhow::Result<bool> {
        self.store
            .lan_host_set_endpoint(host_id, &address.to_string(), port)
    }

    /// Verifies a candidate address for a paired host and only then stores it. The candidate
    /// must present the certificate pinned at pairing (the handshake fails otherwise and no
    /// token is sent) and answer `GET /v2/hello` with this host's own id. `Ok(true)`: the
    /// stored address changed; `Ok(false)`: it already was this one.
    pub fn verify_and_set_endpoint(
        &self,
        host_id: &str,
        address: IpAddr,
        port: u16,
    ) -> Result<bool, LanError> {
        self.check_address(address)?;
        let host = self
            .store
            .lan_host(host_id)
            .map_err(other)?
            .ok_or(LanError::NotFound)?;
        if host.address == address.to_string() && host.port == port {
            return Ok(false);
        }
        let token = self
            .tokens
            .get(host_id)
            .map_err(other)?
            .ok_or(LanError::Unauthorized)?;
        let client = LanClient::with_timeout(
            &Endpoint {
                address,
                port,
                fingerprint: host.fingerprint.clone(),
            },
            Some(token),
            Duration::from_secs(6),
        )?;
        let hello = client.hello()?;
        if hello.host_id != host_id || hello.proto < crate::wire::PROTO_V2 {
            return Err(LanError::Protocol("cihaz kimliği eşleşmedi".into()));
        }
        // Only while the row is still the pairing that was verified: a re-pairing that landed
        // during the (slow) hello keeps its own address.
        self.store
            .lan_host_set_endpoint_if(&host, &address.to_string(), port)
            .map_err(other)
    }

    /// Forgets a host: token, mirror and offline copies are removed.
    pub fn forget(&self, host_id: &str) -> anyhow::Result<()> {
        // The download lock is held across the cancel scan, the row removal and the file
        // deletions, so a download cannot start (and reserve) in between.
        let map = self.downloading.lock().unwrap_or_else(|e| e.into_inner());
        Self::stop_downloads(&map, |(h, _)| h == host_id);
        let rows = self.store.lan_host_remove(host_id)?;
        for r in rows {
            self.delete_offline_files(&r.file_name);
        }
        drop(map);
        self.tokens.delete(host_id)?;
        Ok(())
    }

    /// A client for a paired host (reads the token from the token store).
    pub fn client(&self, host_id: &str) -> Result<LanClient, LanError> {
        self.client_with_timeout(host_id, Duration::from_secs(30))
    }

    fn client_with_timeout(&self, host_id: &str, t: Duration) -> Result<LanClient, LanError> {
        let host = self
            .store
            .lan_host(host_id)
            .map_err(other)?
            .ok_or(LanError::NotFound)?;
        let token = self
            .tokens
            .get(host_id)
            .map_err(other)?
            .ok_or(LanError::Unauthorized)?;
        let endpoint = endpoint_of(&host)?;
        self.check_address(endpoint.address)?;
        LanClient::with_timeout(&endpoint, Some(token), t)
    }

    /// A client with a long timeout for audio streams.
    pub fn stream_client(&self, host_id: &str) -> Result<LanClient, LanError> {
        self.client_with_timeout(host_id, self.cfg.download_timeout)
    }

    // ----- refresh -----

    /// Pulls the host's published catalog into a staged snapshot and activates it atomically.
    /// A failure leaves the previous snapshot in place, marked stale.
    pub fn refresh(&self, host_id: &str) -> Result<RefreshReport, LanError> {
        // One refresh per host at a time; a second caller waits and then sees the first one's
        // result (usually "unchanged").
        let lock = self.host_lock(host_id);
        let _one_at_a_time = lock.lock().unwrap_or_else(|e| e.into_inner());
        self.refresh_locked(host_id)
    }

    /// [`LanReceiver::refresh`] for a caller that already holds the host lock (the outbox
    /// sender refreshes right after an acknowledgement).
    fn refresh_locked(&self, host_id: &str) -> Result<RefreshReport, LanError> {
        let client = self.client(host_id)?;
        let host = self
            .store
            .lan_host(host_id)
            .map_err(other)?
            .ok_or(LanError::NotFound)?;
        // The scope comes from this phone's own record, never from what the host answers.
        let sync = self
            .store
            .lan_host_sync(host_id)
            .map_err(other)?
            .unwrap_or_default();
        if sync.mirror_scope == "account" {
            return match self.refresh_account(&client, &host, &sync) {
                Err(LanError::Refused(code)) if code == "edits_off" => {
                    // The computer turned editing off: the account mirror stays readable
                    // (never downgraded to the published view) and waiting edits are paused.
                    let _ = self.store.lan_outbox_pause(host_id, "edits_off");
                    let _ = self.store.lan_host_mark_stale(host_id, false);
                    Ok(RefreshReport {
                        revision: host.catalog_revision,
                        unchanged: true,
                        tracks: self.store.lan_mirror_track_count(host_id).map_err(other)?,
                        playlists: self
                            .store
                            .lan_mirror_playlists(host_id)
                            .map_err(other)?
                            .len() as u64,
                        copied_lists: 0,
                        rows: 0,
                    })
                }
                Err(e) => {
                    let _ = self.store.lan_host_mark_stale(host_id, true);
                    Err(e)
                }
                Ok(r) => Ok(r),
            };
        }
        let mut restarts = 0;
        loop {
            match self.refresh_once(&client, &host) {
                Err(LanError::StaleCursor(_)) if restarts < 3 => restarts += 1,
                Err(e) => {
                    let _ = self.store.lan_host_mark_stale(host_id, true);
                    return Err(e);
                }
                Ok(r) => return Ok(r),
            }
        }
    }

    /// Pulls the whole account (every playlist, every like, entries with their ids). The paging
    /// is tolerant: the host never answers `stale_cursor` for it, and a change between two
    /// pages only shows up in the next refresh (the account counter moved again).
    fn refresh_account(
        &self,
        client: &LanClient,
        host: &LanHostRecord,
        sync: &flowy_store::LanHostSync,
    ) -> Result<RefreshReport, LanError> {
        let host_id = host.host_id.as_str();
        // An incremental refresh needs a mirror to copy from, the host's token of the last
        // refresh and a generation; every few hours a full one runs anyway (the safety net
        // for anything an incremental refresh cannot see).
        let inc = if host.active_snapshot.is_some() && !sync.library_gen.is_empty() {
            self.store.lan_scan_token(host_id, now_secs())
        } else {
            None
        };
        match self.refresh_account_with(client, host, sync, inc.as_deref()) {
            Err(LanError::StaleCursor(_)) if inc.is_some() => {
                // The host's answer did not fit the mirror (a header whose entries were left
                // out has nothing to copy): start again with everything.
                self.refresh_account_with(client, host, sync, None)
            }
            r => r,
        }
    }

    fn refresh_account_with(
        &self,
        client: &LanClient,
        host: &LanHostRecord,
        sync: &flowy_store::LanHostSync,
        inc: Option<&str>,
    ) -> Result<RefreshReport, LanError> {
        let host_id = host.host_id.as_str();
        let since = host.active_snapshot.map(|_| host.catalog_revision);
        let gen_known = (!sync.library_gen.is_empty()).then_some(sync.library_gen.as_str());
        // Record sync carries the likes of this home: they are not asked for.
        let likes = !self.store.sync_likes_by_records(host_id);
        let mut page = client.catalog_account_with(since, gen_known, None, MAX_PAGE, inc, likes)?;
        if page.host_id != host_id {
            return Err(LanError::Protocol("cihaz kimliği değişmiş".into()));
        }
        let applied = page.device_applied_seq.unwrap_or(0).max(0);
        let generation = page.library_gen.clone().unwrap_or_default();
        if page.unchanged && host.active_snapshot.is_some() {
            let reset = self
                .store
                .lan_account_rebase(host_id, applied, &generation)
                .map_err(other)?;
            if !reset {
                return Ok(RefreshReport {
                    revision: page.revision,
                    unchanged: true,
                    tracks: self.store.lan_mirror_track_count(host_id).map_err(other)?,
                    playlists: self
                        .store
                        .lan_mirror_playlists(host_id)
                        .map_err(other)?
                        .len() as u64,
                    copied_lists: 0,
                    rows: 0,
                });
            }
            // The generation moved under an `unchanged` answer: take a full copy.
            page = client.catalog_account_with(None, None, None, MAX_PAGE, None, likes)?;
        }
        // Whether the answer is still an incremental one (a reset page above is a full copy).
        let inc = inc.filter(|_| page.scan.is_some() && gen_known == page.library_gen.as_deref());
        let applied = page.device_applied_seq.unwrap_or(applied).max(0);
        let generation = page.library_gen.clone().unwrap_or(generation);
        let scan = page.scan.clone();
        let snapshot = self.store.lan_mirror_begin(host_id).map_err(other)?;
        let revision = page.revision;
        let ctx = inc.and_then(|t| {
            let since_at = t.split_once('-')?.0.parse::<i64>().ok()?;
            Some(IncCtx {
                token: t.to_string(),
                since_at,
                old: host.active_snapshot?,
                generation: generation.clone(),
            })
        });
        let scope = StageScope {
            account: true,
            likes,
        };
        match self.stage(client, host_id, snapshot, &mut page, scope, ctx.as_ref()) {
            Ok(stats) => {
                self.store
                    .lan_account_activate(
                        host_id,
                        snapshot,
                        revision,
                        &host.device_id,
                        applied,
                        &generation,
                    )
                    .map_err(other)?;
                if let Some(scan) = scan {
                    self.store
                        .lan_scan_token_put(host_id, &scan, ctx.is_none(), now_secs());
                }
                Ok(RefreshReport {
                    revision,
                    unchanged: false,
                    tracks: stats.tracks,
                    playlists: stats.playlists,
                    copied_lists: stats.copied,
                    rows: stats.rows,
                })
            }
            Err(e) => {
                let _ = self.store.lan_mirror_abort(host_id, snapshot);
                Err(e)
            }
        }
    }

    fn refresh_once(
        &self,
        client: &LanClient,
        host: &LanHostRecord,
    ) -> Result<RefreshReport, LanError> {
        let host_id = host.host_id.as_str();
        let since = host.active_snapshot.map(|_| host.catalog_revision);
        let mut page = client.catalog(since, None, MAX_PAGE)?;
        if page.host_id != host_id {
            return Err(LanError::Protocol("cihaz kimliği değişmiş".into()));
        }
        if page.unchanged && host.active_snapshot.is_some() {
            self.store
                .lan_host_mark_stale(host_id, false)
                .map_err(other)?;
            return Ok(RefreshReport {
                revision: page.revision,
                unchanged: true,
                tracks: self.store.lan_mirror_track_count(host_id).map_err(other)?,
                playlists: self
                    .store
                    .lan_mirror_playlists(host_id)
                    .map_err(other)?
                    .len() as u64,
                copied_lists: 0,
                rows: 0,
            });
        }
        let snapshot = self.store.lan_mirror_begin(host_id).map_err(other)?;
        let revision = page.revision;
        let scope = StageScope {
            account: false,
            likes: !self.store.sync_likes_by_records(host_id),
        };
        let staged = self.stage(client, host_id, snapshot, &mut page, scope, None);
        match staged {
            Ok(stats) => {
                self.store
                    .lan_mirror_activate(host_id, snapshot, revision, &host.device_id)
                    .map_err(other)?;
                Ok(RefreshReport {
                    revision,
                    unchanged: false,
                    tracks: stats.tracks,
                    playlists: stats.playlists,
                    copied_lists: 0,
                    rows: stats.rows,
                })
            }
            Err(e) => {
                let _ = self.store.lan_mirror_abort(host_id, snapshot);
                Err(e)
            }
        }
    }

    fn stage(
        &self,
        client: &LanClient,
        host_id: &str,
        snapshot: i64,
        first: &mut crate::wire::CatalogPage,
        scope: StageScope,
        inc: Option<&IncCtx>,
    ) -> Result<StageStats, LanError> {
        let StageScope { account, likes } = scope;
        let revision = first.revision;
        let (mut tracks, mut playlists, mut rows_total) = (0u64, 0u64, 0u64);
        let mut copied = 0u64;
        let mut like_pos = 0i64;
        let mut known_playlists = std::collections::HashSet::new();
        let mut known_copied: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut list_entries: HashMap<String, usize> = HashMap::new();
        // Aynı anlık görüntüde gönderilen parça kimlikleri (16 bayt/kimlik). Katalogda parçalar
        // listelerden ve beğenilerden önce gelir (`CatalogRow` belgesi); bu kümede olmayan bir
        // Local girdi alıcıda hiç gösterilemeyeceği için saklanmaz.
        let mut staged_tracks: std::collections::HashSet<u128> = std::collections::HashSet::new();
        let mut page_count = 0;
        let mut current = std::mem::replace(
            first,
            crate::wire::CatalogPage {
                host_id: String::new(),
                revision,
                unchanged: false,
                rows: Vec::new(),
                next: None,
                library_gen: None,
                device_applied_seq: None,
                truncated: false,
                scan: None,
            },
        );
        loop {
            page_count += 1;
            // The account scope is tolerant: its pages never go stale.
            if !account && current.revision != revision {
                return Err(LanError::StaleCursor(current.revision));
            }
            rows_total += current.rows.len() as u64;
            if rows_total > MAX_MIRROR_ROWS || page_count > 20_000 {
                return Err(LanError::Protocol("katalog çok büyük".into()));
            }
            let mut batch: Vec<MirrorTrack> = Vec::new();
            for row in current.rows {
                match row {
                    CatalogRow::Track {
                        id,
                        title,
                        artists,
                        album,
                        duration_ms,
                        container,
                        size,
                        rev,
                        cover,
                    } => {
                        if !is_uuid_like(&id)
                            || !matches!(
                                container.as_str(),
                                "mp3" | "flac" | "m4a" | "ogg" | "opus" | "wav"
                            )
                            || rev.len() > 32
                        {
                            return Err(LanError::Protocol("geçersiz parça satırı".into()));
                        }
                        staged_tracks.extend(uuid_key(&id));
                        tracks += 1;
                        if tracks > MAX_MIRROR_TRACKS {
                            return Err(LanError::Protocol("katalog çok büyük".into()));
                        }
                        batch.push(MirrorTrack {
                            track_id: id,
                            title: title.chars().take(512).collect(),
                            artists: artists
                                .into_iter()
                                .take(32)
                                .map(|a| a.chars().take(256).collect())
                                .collect(),
                            album: album.map(|a| a.chars().take(512).collect()),
                            duration_ms,
                            container,
                            size_bytes: size,
                            media_rev: rev,
                            has_cover: cover,
                        });
                    }
                    CatalogRow::Playlist {
                        id,
                        name,
                        count,
                        updated_at,
                    } => {
                        if !flowy_store::is_lan_list_id(&id) {
                            return Err(LanError::Protocol("geçersiz liste".into()));
                        }
                        if known_playlists.len() >= MAX_PLAYLISTS {
                            // The account scope cuts at the limit instead of failing.
                            if account {
                                continue;
                            }
                            return Err(LanError::Protocol("geçersiz liste".into()));
                        }
                        playlists += 1;
                        known_playlists.insert(id.clone());
                        self.store
                            .lan_mirror_put_playlist(
                                host_id,
                                snapshot,
                                &MirrorPlaylist {
                                    playlist_id: id.clone(),
                                    name: name.chars().take(256).collect(),
                                    track_count: count,
                                },
                            )
                            .map_err(other)?;
                        // Incremental: a list the host did not touch since the last refresh
                        // comes without entries; they are copied from the old mirror. When
                        // that cannot be done (the old copy is not what the header says) the
                        // refresh starts over with everything.
                        if let Some(ic) = inc
                            && updated_at.is_some_and(|u| u < ic.since_at)
                        {
                            let n = self
                                .store
                                .lan_mirror_copy_playlist(host_id, ic.old, snapshot, &id, count)
                                .map_err(other)?;
                            match n {
                                Some(_) => {
                                    copied += 1;
                                    known_copied.insert(id.clone());
                                }
                                None => return Err(LanError::StaleCursor(0)),
                            }
                        }
                    }
                    CatalogRow::PlaylistEntry {
                        playlist,
                        pos,
                        entry,
                        uid,
                    } => {
                        if known_copied.contains(&playlist) {
                            // A host that sent entries anyway: they are already copied.
                            continue;
                        }
                        if !known_playlists.contains(&playlist) {
                            if account {
                                continue;
                            }
                            return Err(LanError::Protocol("bilinmeyen liste girdisi".into()));
                        }
                        // Fazla liste girdileri ve geçersiz başvurular sessizce atılır.
                        let stored = list_entries.entry(playlist.clone()).or_default();
                        if *stored < MAX_MIRROR_LIST_ENTRIES
                            && let Some(json) = entry_json(&entry, &staged_tracks)?
                        {
                            *stored += 1;
                            let uid = uid.filter(|u| is_uuid_like(u));
                            self.store
                                .lan_mirror_put_entry_uid(
                                    host_id,
                                    snapshot,
                                    &playlist,
                                    i64::from(pos),
                                    &json,
                                    uid.as_deref(),
                                )
                                .map_err(other)?;
                        }
                    }
                    CatalogRow::Like { pos: _, entry } => {
                        // Fazla beğeni satırları sessizce atılır (anlık görüntü yine geçerli).
                        if likes
                            && like_has_room(like_pos)
                            && let Some(json) = entry_json(&entry, &staged_tracks)?
                        {
                            self.store
                                .lan_mirror_put_like(host_id, snapshot, like_pos, &json)
                                .map_err(other)?;
                            like_pos += 1;
                        }
                    }
                }
            }
            self.store
                .lan_mirror_put_tracks(host_id, snapshot, &batch)
                .map_err(other)?;
            let Some(next) = current.next.clone() else {
                break;
            };
            current = if let Some(ic) = inc {
                client.catalog_account_with(
                    None,
                    Some(&ic.generation),
                    Some(&next),
                    MAX_PAGE,
                    Some(&ic.token),
                    likes,
                )?
            } else if account {
                client.catalog_account_with(None, None, Some(&next), MAX_PAGE, None, likes)?
            } else {
                client.catalog(None, Some(&next), MAX_PAGE)?
            };
        }
        Ok(StageStats {
            tracks,
            playlists,
            rows: rows_total,
            copied,
        })
    }

    // ----- shared account: hello, sending edits -----

    /// `GET /v2/hello` as this phone (it tells the host its identity) and what that means for
    /// the account: the first host that lets this phone edit becomes the account home, edits on
    /// again resume paused ops, edits off pauses the waiting ones (they stay visible).
    pub fn hello(&self, host_id: &str) -> Result<(HelloResponse, HelloOutcome), LanError> {
        let client = self.client(host_id)?;
        let client_id = self.store.lan_client_id(host_id).map_err(other)?;
        let hello = match client.hello_as(&client_id) {
            Err(LanError::NotFound) => {
                // The computer went back to a version without `/v2`: what it could do before no
                // longer holds, and the likes come from its catalog again.
                self.store
                    .lan_host_caps_put(host_id, &[CAP_NONE.to_string()]);
                self.store.sync_client_off(host_id).map_err(other)?;
                return Err(LanError::NotFound);
            }
            r => r?,
        };
        if hello.host_id != host_id {
            return Err(LanError::Protocol("cihaz kimliği değişmiş".into()));
        }
        let outcome = self.note_hello(host_id, &hello)?;
        Ok((hello, outcome))
    }

    /// What a `hello` answer (or an events answer carrying `edits`) means for the account.
    pub fn note_hello(
        &self,
        host_id: &str,
        hello: &HelloResponse,
    ) -> Result<HelloOutcome, LanError> {
        // A phone identity the host could not bind is told apart from "edits are off": the
        // paused edits show what to do about it.
        self.store.lan_host_caps_put(host_id, &hello.caps);
        let code = match hello.client_state.as_deref() {
            Some("conflict") => "client_id_conflict",
            Some("mismatch") => "client_id_mismatch",
            _ => "edits_off",
        };
        self.note_edits_with(
            host_id,
            hello.perms.edits,
            hello.account_revision,
            hello.library_gen.as_deref(),
            code,
        )
    }

    /// See [`LanReceiver::note_hello`]; `revision` and `generation` are the host's account
    /// counter and generation when it told them.
    pub fn note_edits(
        &self,
        host_id: &str,
        edits: bool,
        revision: Option<i64>,
        generation: Option<&str>,
    ) -> Result<HelloOutcome, LanError> {
        self.note_edits_with(host_id, edits, revision, generation, "edits_off")
    }

    fn note_edits_with(
        &self,
        host_id: &str,
        edits: bool,
        revision: Option<i64>,
        generation: Option<&str>,
        pause_code: &str,
    ) -> Result<HelloOutcome, LanError> {
        let mut out = HelloOutcome::default();
        let host = self
            .store
            .lan_host(host_id)
            .map_err(other)?
            .ok_or(LanError::NotFound)?;
        let sync = self
            .store
            .lan_host_sync(host_id)
            .map_err(other)?
            .unwrap_or_default();
        if edits {
            if !sync.account_home {
                match self.store.lan_account_home().map_err(other)? {
                    None => {
                        // Conditional: a phone-side provisional home set meanwhile wins.
                        let _ = self
                            .store
                            .lan_set_account_home_if_none(host_id)
                            .map_err(other)?;
                    }
                    // A home the phone picked before any computer confirmed edits (the first add
                    // to a computer list) never proved anything: it gives way to the computer
                    // that does allow edits, unless ops still wait for it (they stay bound to it;
                    // the owner may drop them explicitly). Check and write are one transaction.
                    Some(h) if h != host_id => {
                        let _ = self
                            .store
                            .lan_set_account_home_if_unproven(host_id, &h)
                            .map_err(other)?;
                    }
                    Some(_) => {}
                }
            }
            let is_home = self.store.lan_account_home().map_err(other)?.as_deref() == Some(host_id);
            if is_home {
                if sync.mirror_scope != "account" {
                    self.store
                        .lan_set_mirror_scope(host_id, "account")
                        .map_err(other)?;
                    out.refresh_needed = true;
                }
                // A resume trigger: the host says edits are allowed.
                out.resumed = self.store.lan_outbox_resume(host_id).map_err(other)?;
                out.edits = true;
                out.is_home = true;
                let newer = revision.is_some_and(|r| r != host.catalog_revision);
                let other_gen = generation.is_some_and(|g| g != sync.library_gen);
                out.refresh_needed |= newer || other_gen;
            }
        } else if sync.account_home {
            out.is_home = true;
            out.paused = self
                .store
                .lan_outbox_pause(host_id, pause_code)
                .map_err(other)?;
        }
        Ok(out)
    }

    /// Sends what waits in the outbox and, when the computer acknowledged something, refreshes
    /// the account mirror (under the same host lock, so the send, the acknowledgement and the
    /// refresh are one cycle no other refresh can interleave with).
    pub fn flush_outbox(&self, host_id: &str) -> Result<FlushReport, LanError> {
        let lock = self.host_lock(host_id);
        let _one_at_a_time = lock.lock().unwrap_or_else(|e| e.into_inner());
        self.flush_locked(host_id)
    }

    fn flush_locked(&self, host_id: &str) -> Result<FlushReport, LanError> {
        let mut report = FlushReport::default();
        let sync = self
            .store
            .lan_host_sync(host_id)
            .map_err(other)?
            .unwrap_or_default();
        if !sync.account_home {
            return Ok(report);
        }
        let client = self.client(host_id)?;
        let client_id = self.store.lan_client_id(host_id).map_err(other)?;
        let mut need_refresh = false;
        for _ in 0..20 {
            let confirmed = self
                .store
                .lan_host_sync(host_id)
                .map_err(other)?
                .map_or(0, |s| s.confirmed_seq);
            let batch = self
                .store
                .lan_outbox_take_batch(host_id, MAX_OPS_PER_BATCH, MAX_PACK_BYTES)
                .map_err(other)?;
            if batch.is_empty() {
                break;
            }
            let ids: Vec<String> = batch.iter().map(|o| o.op_id.clone()).collect();
            // While an op that left earlier has no answer yet the host may have applied it:
            // its log entry must survive, so nothing is acknowledged for pruning meanwhile.
            let confirmed = if self
                .store
                .lan_outbox_has_unconfirmed_sent(host_id, &ids)
                .map_err(other)?
            {
                0
            } else {
                confirmed
            };
            let body = OpsRequestBody {
                client_id: client_id.clone(),
                acked_through: confirmed,
                ops: batch.into_iter().map(|o| o.raw).collect(),
            };
            match client.post_ops(&body) {
                Ok(resp) => {
                    // Exactly one answer per sent op, by id: a reply naming other ops (or
                    // one twice) must not settle or delete anything.
                    if !flowy_store::ops_reply_valid(
                        &ids,
                        &resp.results,
                        resp.device_applied_seq,
                        resp.account_revision,
                    ) || !flowy_store::library_gen_valid(&resp.library_gen)
                    {
                        self.store
                            .lan_outbox_retry_later(host_id, &ids, true, true)
                            .map_err(other)?;
                        return Err(LanError::Protocol("işlem yanıtı eşleşmiyor".into()));
                    }
                    let applied = self
                        .store
                        .lan_outbox_apply_response(
                            host_id,
                            &ids,
                            &resp.results,
                            resp.device_applied_seq,
                            &resp.library_gen,
                            resp.account_revision,
                        )
                        .map_err(other)?;
                    report.sent += ids.len();
                    report.acked += applied.acked;
                    report.dropped += applied.dropped;
                    report.failed += applied.failed;
                    report.paused += applied.paused;
                    if applied.gen_reset {
                        need_refresh = true;
                        break;
                    }
                    if applied.acked > 0 && !applied.cleaned {
                        need_refresh = true;
                    }
                    if applied.paused > 0 || applied.deferred > 0 {
                        break;
                    }
                }
                Err(e) => {
                    match &e {
                        // The computer itself turned this request away: its ops were not
                        // applied by it (unless an earlier send had an unknown outcome).
                        LanError::Refused(code) if code == "edits_off" => {
                            self.store
                                .lan_outbox_pause_refused(host_id, "edits_off", &ids)
                                .map_err(other)?;
                        }
                        LanError::Unauthorized => {
                            self.store
                                .lan_outbox_pause_refused(host_id, "revoked", &ids)
                                .map_err(other)?;
                        }
                        LanError::Refused(code) if code.starts_with("client_id_") => {
                            self.store
                                .lan_outbox_pause_refused(host_id, code, &ids)
                                .map_err(other)?;
                        }
                        // The computer answered "not processed" (busy, rate limited, stopping):
                        // nothing was applied by this send; an earlier unknown outcome stays.
                        LanError::Refused(code)
                            if matches!(code.as_str(), "rate_limited" | "busy" | "stopped") =>
                        {
                            self.store
                                .lan_outbox_retry_later(host_id, &ids, false, false)
                                .map_err(other)?;
                        }
                        // An internal error or a 5xx may come after the computer applied it; a
                        // reply that never came back or could not be read says nothing either.
                        LanError::Refused(code)
                            if code == "internal" || code.starts_with("HTTP 5") =>
                        {
                            self.store
                                .lan_outbox_retry_later(host_id, &ids, false, true)
                                .map_err(other)?;
                        }
                        LanError::NoAnswer(_) => {
                            self.store
                                .lan_outbox_retry_later(host_id, &ids, false, true)
                                .map_err(other)?;
                        }
                        // No connection at all (or cancelled / not serialisable): certainly
                        // nothing left the phone.
                        LanError::Network(_) | LanError::Cancelled | LanError::Other(_) => {
                            self.store
                                .lan_outbox_retry_later(host_id, &ids, false, false)
                                .map_err(other)?;
                        }
                        _ => {
                            self.store
                                .lan_outbox_retry_later(host_id, &ids, true, false)
                                .map_err(other)?;
                        }
                    }
                    if report.acked > 0 {
                        let _ = self.refresh_locked(host_id);
                    }
                    return Err(e);
                }
            }
        }
        if need_refresh {
            self.refresh_locked(host_id)?;
            report.refreshed = true;
        }
        Ok(report)
    }

    // ----- record sync -----

    /// One record sync round with the account home: both sides end with the same likes and, when
    /// both allow it, the same listening history. Runs under
    /// the host lock, so no catalog refresh sees a half finished first merge. A round that breaks
    /// off is harmless; the next one goes on where it stopped.
    pub fn sync_round(&self, host_id: &str) -> Result<SyncReport, LanError> {
        let lock = self.host_lock(host_id);
        let _one_at_a_time = lock.lock().unwrap_or_else(|e| e.into_inner());
        let caps = self.store.lan_host_caps(host_id);
        if !caps.iter().any(|c| c == CAP_SYNC_RECORDS) {
            return if caps.is_empty() {
                Ok(SyncReport::default())
            } else {
                self.sync_left(host_id)
            };
        }
        let mut report = SyncReport::default();
        match self.sync_steps(host_id, &mut report) {
            Ok(()) => Ok(report),
            // What the finished steps did is committed: the caller must hear of it.
            Err(_) if report != SyncReport::default() => {
                report.broke_off = true;
                Ok(report)
            }
            Err(e) => Err(e),
        }
    }

    fn sync_steps(&self, host_id: &str, report: &mut SyncReport) -> Result<(), LanError> {
        let env = flowy_store::OpEnv {
            valid_video_id: flowy_ytmusic::is_valid_video_id,
            video_thumbnails: flowy_ytmusic::video_thumbnails,
        };
        let client = self.client(host_id)?;
        let mut left = false;
        let (mut event_steps, mut idle) = (0, 0);
        self.store.sync_events_unsure(host_id).map_err(other)?;
        for _ in 0..MAX_SYNC_STEPS {
            let Some(req) = self
                .store
                .sync_client_request(host_id, &env)
                .map_err(other)?
            else {
                return Ok(());
            };
            report.changed |= req.changed;
            report.held += req.held;
            let events: usize = req.body.streams.iter().map(|s| s.events.len()).sum();
            report.events_sent += events;
            let resp = match client.post_sync(&req.body) {
                Ok(r) => r,
                Err(LanError::NotFound) => {
                    let mut caps = self.store.lan_host_caps(host_id);
                    caps.retain(|c| c != CAP_SYNC_RECORDS);
                    if caps.is_empty() {
                        caps.push(CAP_NONE.to_string());
                    }
                    self.store.lan_host_caps_put(host_id, &caps);
                    left = true;
                    break;
                }
                Err(LanError::Refused(code)) if code == "sync_off" => {
                    left = true;
                    break;
                }
                Err(e) => return Err(e),
            };
            let step = self
                .store
                .sync_client_response(host_id, &req, &resp, &env)
                .map_err(|e| LanError::Protocol(e.to_string()))?;
            report.changed |= step.changed || step.merged_now;
            report.merged_now |= step.merged_now;
            report.history |= step.history;
            report.held += step.held;
            report.history_held += step.history_held;
            if !step.again {
                return Ok(());
            }
            let moved = events + req.body.records.len() + resp.records.len() > 0
                || resp.streams.iter().any(|s| !s.events.is_empty());
            idle = if moved { 0 } else { idle + 1 };
            if idle >= MAX_IDLE_STEPS {
                report.stalled = true;
                break;
            }
            if step.only_events {
                event_steps += 1;
                if event_steps >= MAX_EVENT_STEPS {
                    break;
                }
            }
        }
        if left {
            report.changed |= self.sync_left(host_id)?.changed;
        } else {
            report.more = true;
        }
        Ok(())
    }

    /// The computer does not sync records (any more): its likes are shown from the mirror again.
    fn sync_left(&self, host_id: &str) -> Result<SyncReport, LanError> {
        let left = self.store.sync_client_off(host_id).map_err(other)?;
        if left {
            let _ = self.refresh_locked(host_id);
        }
        Ok(SyncReport {
            changed: left,
            ..Default::default()
        })
    }

    // ----- reading the mirror -----

    pub fn tracks(
        &self,
        host_id: &str,
        after: Option<&str>,
        limit: usize,
    ) -> anyhow::Result<Vec<Track>> {
        Ok(self
            .store
            .lan_mirror_tracks(host_id, after, limit)?
            .iter()
            .map(|t| t.to_track(host_id))
            .collect())
    }

    pub fn playlists(&self, host_id: &str) -> anyhow::Result<Vec<MirrorPlaylist>> {
        self.store.lan_mirror_playlists(host_id)
    }

    fn entries_to_tracks(&self, host_id: &str, jsons: Vec<String>) -> anyhow::Result<Vec<Track>> {
        mirror_entries_to_tracks(&self.store, host_id, &jsons, usize::MAX)
    }

    /// At most `MAX_MIRROR_LIST_ENTRIES` entries (the store bounds the read itself).
    pub fn playlist_tracks(&self, host_id: &str, playlist_id: &str) -> anyhow::Result<Vec<Track>> {
        let jsons = self
            .store
            .lan_mirror_playlist_entries(host_id, playlist_id)?;
        self.entries_to_tracks(host_id, jsons)
    }

    /// The shown rows of a mirrored list, each with the entry id (UID) it was made from: one
    /// read, so a row and its UID can never come from two different states of the mirror.
    pub fn playlist_rows(
        &self,
        host_id: &str,
        playlist_id: &str,
    ) -> anyhow::Result<Vec<(Track, Option<String>)>> {
        let mut out = Vec::new();
        for e in self
            .store
            .lan_mirror_playlist_entries_effective(host_id, playlist_id)?
        {
            if let Some(t) = mirror_entry_to_track(&self.store, host_id, &e.json)? {
                out.push((t, e.uid));
            }
        }
        Ok(out)
    }

    /// At most `MAX_MIRROR_LIKES` entries (the store bounds the read itself).
    pub fn liked_tracks(&self, host_id: &str) -> anyhow::Result<Vec<Track>> {
        if self.store.sync_likes_by_records(host_id) {
            // One set of likes on both devices (`sync`).
            return self.store.liked();
        }
        let jsons = self.store.lan_mirror_likes(host_id)?;
        self.entries_to_tracks(host_id, jsons)
    }

    /// The mirrored track behind a `lan` track id, if it is in the active snapshot.
    pub fn mirror_track(
        &self,
        lan_track_id: &str,
    ) -> anyhow::Result<Option<(String, MirrorTrack)>> {
        let Some((host, track)) = split_lan_track_id(lan_track_id) else {
            return Ok(None);
        };
        Ok(self
            .store
            .lan_mirror_track(host, track)?
            .map(|t| (host.to_string(), t)))
    }

    // ----- offline copies -----

    fn paths(&self, file_name: &str) -> (PathBuf, PathBuf) {
        let done = self.offline_dir.join(file_name);
        let part = self.offline_dir.join(format!("{file_name}{PART_SUFFIX}"));
        (done, part)
    }

    fn delete_offline_files(&self, file_name: &str) {
        if !valid_file_name(file_name) {
            return;
        }
        let (done, part) = self.paths(file_name);
        let _ = std::fs::remove_file(done);
        let _ = std::fs::remove_file(part);
    }

    /// Path of a complete offline copy, if there is one.
    pub fn offline_file(&self, host_id: &str, track_id: &str) -> Option<(PathBuf, LanOfflineRow)> {
        let row = self.store.lan_offline_get(host_id, track_id).ok()??;
        if row.state != OFFLINE_COMPLETE || !valid_file_name(&row.file_name) {
            return None;
        }
        let (done, _) = self.paths(&row.file_name);
        let len = std::fs::metadata(&done).ok()?.len();
        (len == row.expected_len).then_some((done, row))
    }

    pub fn offline_rows(&self, host_id: Option<&str>) -> anyhow::Result<Vec<LanOfflineRow>> {
        self.store.lan_offline_list(host_id)
    }

    /// Tells in-flight downloads that match to stop and clean up after themselves.
    fn stop_downloads(
        map: &HashMap<(String, String), Arc<AtomicBool>>,
        pick: impl Fn(&(String, String)) -> bool,
    ) {
        for (k, flag) in map {
            if pick(k) {
                flag.store(true, Ordering::SeqCst);
            }
        }
    }

    fn begin_download(&self, host_id: &str, track_id: &str) -> Result<DownloadSlot, LanError> {
        let key = (host_id.to_string(), track_id.to_string());
        let mut map = self.downloading.lock().unwrap_or_else(|e| e.into_inner());
        if map.contains_key(&key) {
            return Err(LanError::Other("bu parça zaten indiriliyor".into()));
        }
        let removed = Arc::new(AtomicBool::new(false));
        map.insert(key.clone(), removed.clone());
        Ok(DownloadSlot {
            key,
            removed,
            map: self.downloading.clone(),
        })
    }

    /// Deletes an offline copy (complete or partial) and its row.
    pub fn remove_offline(&self, host_id: &str, track_id: &str) -> anyhow::Result<()> {
        let map = self.downloading.lock().unwrap_or_else(|e| e.into_inner());
        Self::stop_downloads(&map, |(h, t)| h == host_id && t == track_id);
        if let Some(row) = self.store.lan_offline_get(host_id, track_id)? {
            self.delete_offline_files(&row.file_name);
        }
        self.store.lan_offline_remove(host_id, track_id)?;
        drop(map);
        Ok(())
    }

    /// Brings the offline rows and files back in step (run at startup): rows whose file is
    /// gone or the wrong size are dropped, partial progress follows the real `.part` size, and
    /// files nobody owns are deleted.
    ///
    /// Only on a database file: the in-memory fallback has no rows, so every real copy would
    /// look like nobody's.
    pub fn reconcile_offline(&self) -> anyhow::Result<()> {
        if !self.store.is_persistent() {
            return Ok(());
        }
        let rows = self.store.lan_offline_list(None)?;
        let mut owned = std::collections::HashSet::new();
        for r in rows {
            if !valid_file_name(&r.file_name) {
                self.store.lan_offline_remove(&r.host_id, &r.track_id)?;
                continue;
            }
            owned.insert(r.file_name.clone());
            let (done, part) = self.paths(&r.file_name);
            let done_len = std::fs::metadata(&done).ok().map(|m| m.len());
            let part_len = std::fs::metadata(&part).ok().map(|m| m.len());
            if r.state == OFFLINE_COMPLETE {
                if done_len != Some(r.expected_len) {
                    self.delete_offline_files(&r.file_name);
                    self.store.lan_offline_remove(&r.host_id, &r.track_id)?;
                }
                let _ = std::fs::remove_file(&part);
            } else {
                match part_len {
                    Some(n) if n <= r.expected_len => self.store.lan_offline_set_progress(
                        &r.host_id,
                        &r.track_id,
                        n,
                        OFFLINE_PARTIAL,
                    )?,
                    Some(_) => {
                        let _ = std::fs::remove_file(&part);
                        self.store.lan_offline_set_progress(
                            &r.host_id,
                            &r.track_id,
                            0,
                            OFFLINE_PARTIAL,
                        )?;
                    }
                    None => self.store.lan_offline_set_progress(
                        &r.host_id,
                        &r.track_id,
                        0,
                        OFFLINE_PARTIAL,
                    )?,
                }
            }
        }
        if let Ok(dir) = std::fs::read_dir(&self.offline_dir) {
            for e in dir.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                let base = name.strip_suffix(PART_SUFFIX).unwrap_or(&name);
                if valid_file_name(base) && !owned.contains(base) {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
        Ok(())
    }

    /// Downloads one track for offline use: into a generated temp file, resuming a partial
    /// one when the revision and length agree, verified, then renamed into place. Returns the
    /// path of the complete copy. `progress(done, total)` is called as bytes arrive; set
    /// `cancel` to stop (the partial file is kept for a later resume).
    pub fn download(
        &self,
        host_id: &str,
        track_id: &str,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(u64, u64),
    ) -> Result<PathBuf, LanError> {
        if !is_uuid_like(host_id) || !is_uuid_like(track_id) {
            return Err(LanError::NotFound);
        }
        // Taken out of the queue before it started: no reservation, no `.part`.
        if cancel.load(Ordering::SeqCst) {
            return Err(LanError::Cancelled);
        }
        let track = self
            .store
            .lan_mirror_track(host_id, track_id)
            .map_err(other)?
            .ok_or(LanError::NotFound)?;
        // A copy whose row dies with the process would be an orphan at the next start.
        if !self.store.is_persistent() {
            return Err(LanError::Other(
                "veritabanı açılamadı: indirme kapalı".into(),
            ));
        }
        let expected = track.size_bytes;
        if expected > MAX_OFFLINE_TRACK_BYTES {
            return Err(LanError::Other("dosya çok büyük".into()));
        }
        if let Some((path, row)) = self.offline_file(host_id, track_id)
            && row.media_rev == track.media_rev
        {
            return Ok(path);
        }
        let slot = self.begin_download(host_id, track_id)?;
        let mut file_name = None;
        let result = self.download_inner(
            host_id,
            track_id,
            &track,
            &slot,
            &mut file_name,
            cancel,
            progress,
        );
        if let Err(e) = &result {
            // Whatever way it failed, the cleanup runs under the same lock as `remove_offline`
            // and the reservation, so the three cannot interleave. A plain cancel or a dropped
            // connection keeps the `.part` and the row for a later resume (the reservation
            // stays counted); every other failure (changed file, ETag mismatch, quota, copy
            // removed meanwhile) removes the `.part`, the row and the reservation together.
            let _map = self.downloading.lock().unwrap_or_else(|e| e.into_inner());
            let removed = slot.removed.load(Ordering::SeqCst);
            // Only a partial file with bytes in it is worth resuming; an attempt that got
            // nowhere leaves neither a `.part` nor a reservation behind.
            let has_bytes = file_name
                .as_ref()
                .is_some_and(|n| std::fs::metadata(self.paths(n).1).is_ok_and(|m| m.len() > 0));
            let resumable =
                !removed && has_bytes && matches!(e, LanError::Cancelled | LanError::Network(_));
            if let Some(name) = &file_name
                && !resumable
            {
                let owns_row = self
                    .store
                    .lan_offline_get(host_id, track_id)
                    .ok()
                    .flatten()
                    .is_some_and(|r| &r.file_name == name);
                self.delete_offline_files(name);
                if owns_row {
                    let _ = self.store.lan_offline_remove(host_id, track_id);
                }
            }
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn download_inner(
        &self,
        host_id: &str,
        track_id: &str,
        track: &MirrorTrack,
        slot: &DownloadSlot,
        file_name_out: &mut Option<String>,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(u64, u64),
    ) -> Result<PathBuf, LanError> {
        let expected = track.size_bytes;
        std::fs::create_dir_all(&self.offline_dir).map_err(other)?;
        // Everything that decides the row and the file name happens under the same lock as
        // `remove_offline` / `forget`: a removal that already ran is seen (`removed`), one that
        // comes later waits and then cancels and cleans this reservation.
        let (file_name, have) = {
            let _map = self.downloading.lock().unwrap_or_else(|e| e.into_inner());
            if slot.removed.load(Ordering::SeqCst) || cancel.load(Ordering::SeqCst) {
                return Err(LanError::Cancelled);
            }
            let existing = self
                .store
                .lan_offline_get(host_id, track_id)
                .map_err(other)?;
            // A copy of another revision is stale: start over under a fresh name.
            let reusable = existing
                .as_ref()
                .filter(|r| r.media_rev == track.media_rev && valid_file_name(&r.file_name));
            // The old copy of another revision is deleted only after the new reservation is
            // committed (below); a rejected one keeps the old copy and its row.
            let stale_old = existing
                .as_ref()
                .filter(|_| reusable.is_none())
                .map(|r| r.file_name.clone());
            let file_name = reusable
                .map(|r| r.file_name.clone())
                .unwrap_or_else(|| format!("{}{AUDIO_SUFFIX}", uuid::Uuid::new_v4()));
            *file_name_out = Some(file_name.clone());
            let (_, part_path) = self.paths(&file_name);
            let mut have = std::fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);
            if have > expected || reusable.is_none() {
                have = 0;
            }
            let row = LanOfflineRow {
                host_id: host_id.to_string(),
                track_id: track_id.to_string(),
                media_rev: track.media_rev.clone(),
                expected_len: expected,
                file_name: file_name.clone(),
                state: OFFLINE_PARTIAL.to_string(),
                bytes_done: have,
                title: track.title.clone(),
                artists: track.artists.clone(),
                album: track.album.clone(),
                duration_ms: track.duration_ms,
                container: track.container.clone(),
                updated_at: 0,
            };
            // Room is reserved and the row written in one transaction: two downloads near the
            // quota cannot both pass, and a forgotten host is not recreated.
            match self
                .store
                .lan_offline_reserve(&row, self.cfg.offline_quota)
                .map_err(other)?
            {
                LanReserve::Reserved => {
                    if let Some(old) = stale_old.as_deref()
                        && old != file_name
                    {
                        self.delete_offline_files(old);
                    }
                }
                LanReserve::QuotaFull => {
                    if reusable.is_none() {
                        let _ = std::fs::remove_file(&part_path);
                    }
                    return Err(LanError::Other("çevrimdışı alan kotası dolu".into()));
                }
                LanReserve::HostGone => return Err(LanError::NotFound),
            }
            (file_name, have)
        };
        let (done_path, part_path) = self.paths(&file_name);
        let mut have = have;
        let removed = slot.removed.clone();
        let cancel_now = || cancel.load(Ordering::SeqCst) || removed.load(Ordering::SeqCst);
        // A removed copy is cleaned by `download` under the shared lock; here it only
        // reports the cancellation.
        let gone = |e: LanError| -> LanError {
            if removed.load(Ordering::SeqCst) {
                LanError::Cancelled
            } else {
                e
            }
        };

        let mut file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&part_path)
            .map_err(other)?;
        if have < expected || expected == 0 {
            let client = self.stream_client(host_id)?;
            let etag = format!("\"{}\"", track.media_rev);
            let range = (have > 0).then(|| format!("bytes={have}-"));
            let resp = client.audio(
                track_id,
                range.as_deref(),
                (have > 0).then_some(etag.as_str()),
            )?;
            let status = resp.status().as_u16();
            let resp_etag = resp
                .headers()
                .get("etag")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            if resp_etag.as_deref() != Some(etag.as_str()) {
                // The host serves another revision than the catalog said; `download` removes
                // the `.part`, the row and the reservation under the shared lock.
                return Err(LanError::Changed);
            }
            match status {
                206 => {
                    let ok = resp
                        .headers()
                        .get("content-range")
                        .and_then(|v| v.to_str().ok())
                        .and_then(parse_content_range)
                        .is_some_and(|(a, total)| a == have && total == expected);
                    if !ok {
                        return Err(LanError::Changed);
                    }
                }
                200 => {
                    // No (or refused) range: the whole file comes again.
                    if resp.content_length() != Some(expected) {
                        return Err(LanError::Changed);
                    }
                    have = 0;
                }
                _ => return Err(LanError::Changed),
            }
            file.set_len(have).map_err(other)?;
            file.seek(SeekFrom::Start(have)).map_err(other)?;
            let mut written = have;
            let mut body = resp;
            let mut buf = vec![0u8; 64 * 1024];
            let mut last_saved = written;
            loop {
                if cancel_now() {
                    let _ = file.sync_all();
                    let _ = self.store.lan_offline_set_progress(
                        host_id,
                        track_id,
                        written,
                        OFFLINE_PARTIAL,
                    );
                    return Err(gone(LanError::Cancelled));
                }
                let n = match body.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        let _ = file.sync_all();
                        let _ = self.store.lan_offline_set_progress(
                            host_id,
                            track_id,
                            written,
                            OFFLINE_PARTIAL,
                        );
                        return Err(LanError::Network(e.to_string()));
                    }
                };
                if written + n as u64 > expected {
                    return Err(LanError::Changed);
                }
                file.write_all(&buf[..n]).map_err(other)?;
                written += n as u64;
                progress(written, expected);
                if written - last_saved >= 1024 * 1024 {
                    last_saved = written;
                    let _ = self.store.lan_offline_set_progress(
                        host_id,
                        track_id,
                        written,
                        OFFLINE_PARTIAL,
                    );
                }
            }
            file.sync_all().map_err(other)?;
            if written != expected {
                // Short body: keep the partial for a resume.
                let _ = self.store.lan_offline_set_progress(
                    host_id,
                    track_id,
                    written,
                    OFFLINE_PARTIAL,
                );
                return Err(LanError::Network("akış erken bitti".into()));
            }
        }
        drop(file);
        // Verify before promoting.
        let len = std::fs::metadata(&part_path).map_err(other)?.len();
        if len != expected {
            return Err(LanError::Changed);
        }
        if cancel_now() {
            return Err(gone(LanError::Cancelled));
        }
        // Atomic replace, then the row flips to complete only if it still names this file.
        std::fs::rename(&part_path, &done_path).map_err(other)?;
        let still_wanted = self
            .store
            .lan_offline_complete(host_id, track_id, &file_name)
            .map_err(other)?;
        if !still_wanted {
            let _ = std::fs::remove_file(&done_path);
            return Err(LanError::Cancelled);
        }
        progress(expected, expected);
        Ok(done_path)
    }

    /// Opens a complete offline copy for reading.
    pub fn open_offline(&self, host_id: &str, track_id: &str) -> Option<(File, u64, String)> {
        let (path, row) = self.offline_file(host_id, track_id)?;
        let f = File::open(path).ok()?;
        Some((f, row.expected_len, row.container))
    }
}

/// Bounds every field of an entry before it is stored (a host cannot grow the database with
/// one oversized row).
///
/// Yerel (`Local`) girdi, aynı anlık görüntüde gönderilmiş bir parçaya (`staged`) başvurmalıdır;
/// aksi hâlde sessizce atlanır (`Ok(None)`): böyle bir girdi hiçbir listede görünmez, ama
/// okuyan taraf onu her seferinde sorgulamak zorunda kalırdı.
fn entry_json(
    e: &LanEntry,
    staged: &std::collections::HashSet<u128>,
) -> Result<Option<String>, LanError> {
    fn cap(s: &str, n: usize) -> String {
        s.chars().filter(|c| !c.is_control()).take(n).collect()
    }
    let bounded = match e {
        LanEntry::Local { track_id } => {
            if !is_uuid_like(track_id) {
                return Err(LanError::Protocol("geçersiz liste girdisi".into()));
            }
            if !uuid_key(track_id).is_some_and(|k| staged.contains(&k)) {
                return Ok(None);
            }
            LanEntry::Local {
                track_id: track_id.clone(),
            }
        }
        LanEntry::Ref {
            provider,
            id,
            title,
            artists,
            album,
            duration_ms,
        } => {
            if provider.len() > 32 || id.len() > 128 {
                return Err(LanError::Protocol("geçersiz liste girdisi".into()));
            }
            // Denetim karakterleri atıldıktan SONRA bakılır (yalnız denetim karakterinden
            // oluşan değer boş sayılır) ve yalnız izinli sağlayıcı + geçerli kimlik saklanır;
            // diğer başvurular sessizce atlanır.
            let (provider, id) = (cap(provider, 32), cap(id, 128));
            if !ref_is_acceptable(&provider, &id) {
                return Ok(None);
            }
            LanEntry::Ref {
                provider,
                id,
                title: cap(title, 512),
                artists: artists.iter().take(32).map(|a| cap(a, 256)).collect(),
                album: album.as_deref().map(|a| cap(a, 512)),
                duration_ms: *duration_ms,
            }
        }
    };
    serde_json::to_string(&bounded).map(Some).map_err(other)
}

/// `<uuid>.audio` only: the one shape this module ever generates.
fn valid_file_name(name: &str) -> bool {
    name.strip_suffix(AUDIO_SUFFIX).is_some_and(is_uuid_like)
}

/// `bytes A-B/T` -> (A, T).
fn parse_content_range(v: &str) -> Option<(u64, u64)> {
    let rest = v.trim().strip_prefix("bytes")?.trim_start();
    let (range, total) = rest.split_once('/')?;
    let a = range.split_once('-')?.0.trim().parse().ok()?;
    Some((a, total.trim().parse().ok()?))
}

/// UUID biçimli bir kimliğin 128 bit değeri (büyük/küçük harf ayrımsız); başka biçim `None`.
fn uuid_key(id: &str) -> Option<u128> {
    if !is_uuid_like(id) {
        return None;
    }
    let hex: String = id.chars().filter(|c| *c != '-').collect();
    u128::from_str_radix(&hex, 16).ok()
}

/// Aynadaki liste/beğeni girdilerini (`entry_json`) şarkıya çevirir; en çok `limit` şarkı döner.
/// Başvuru girdisinin (YouTube Music) kapağı video kimliğinden türetilir; başka sağlayıcılar
/// ve geçersiz kimlikler kapaksız kalır. Kapak seçimi için ilk girdileri okuyan kitaplık
/// kartları da bunu kullanır.
pub fn mirror_entries_to_tracks(
    store: &flowy_store::Store,
    host_id: &str,
    jsons: &[String],
    limit: usize,
) -> anyhow::Result<Vec<Track>> {
    let mut out = Vec::new();
    for j in jsons {
        if out.len() >= limit {
            break;
        }
        if let Some(t) = mirror_entry_to_track(store, host_id, j)? {
            out.push(t);
        }
    }
    Ok(out)
}

/// Bir ayna girdisinin gösterilen şarkısı; çözülemeyen (bilinmeyen yerel şarkı, kabul
/// edilmeyen başvuru, bozuk kayıt) girdi `None` döner.
pub fn mirror_entry_to_track(
    store: &flowy_store::Store,
    host_id: &str,
    json: &str,
) -> anyhow::Result<Option<Track>> {
    let Ok(entry) = serde_json::from_str::<LanEntry>(json) else {
        return Ok(None);
    };
    Ok(match entry {
        LanEntry::Local { track_id } => store
            .lan_mirror_track(host_id, &track_id)?
            .map(|t| t.to_track(host_id)),
        LanEntry::Ref {
            provider,
            id,
            title,
            artists,
            album,
            duration_ms,
        } => {
            if !ref_is_acceptable(&provider, &id) {
                return Ok(None);
            }
            Some(Track {
                thumbnails: ref_thumbnails(&provider, &id),
                provider,
                id,
                title,
                artists: artists
                    .into_iter()
                    .map(|name| ArtistRef { id: None, name })
                    .collect(),
                album: album.map(|name| AlbumRef {
                    id: String::new(),
                    name,
                }),
                duration_ms,
                explicit: false,
                view_count: None,
            })
        }
    })
}

/// Sıradaki beğeni (0 tabanlı sıra) tavan içinde mi.
fn like_has_room(next_pos: i64) -> bool {
    usize::try_from(next_pos).is_ok_and(|p| p < MAX_MIRROR_LIKES)
}

/// Aynadaki bir başvuru girdisi şarkıya dönüşebilir mi: yalnız YouTube Music ve geçerli
/// 11 karakterlik video kimliği (başka sağlayıcılar, `lan`/`local`, boşluklu ya da yol/URL
/// benzeri kimlikler ne saklanır ne çalınır ne beğenilir ne indirilir).
fn ref_is_acceptable(provider: &str, id: &str) -> bool {
    provider == flowy_ytmusic::PROVIDER_ID && flowy_ytmusic::is_valid_video_id(id)
}

/// Bir başvuru girdisinin kapağı: yalnız YouTube Music ve geçerli video kimliği için
/// (kimlikten türetilir, ağ yok); diğer her durumda boş.
pub fn ref_thumbnails(provider: &str, id: &str) -> Vec<flowy_plugin_api::Thumbnail> {
    if provider == flowy_ytmusic::PROVIDER_ID {
        flowy_ytmusic::video_thumbnails(id)
    } else {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn offline_file_names_are_generated_shapes_only() {
        assert!(valid_file_name(&format!("{}.audio", uuid::Uuid::new_v4())));
        assert!(!valid_file_name("../x.audio"));
        assert!(!valid_file_name("song.mp3"));
        assert!(!valid_file_name(
            "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa.audio.part"
        ));
    }

    #[test]
    fn ref_thumbnails_only_for_ytmusic_with_valid_id() {
        let ok = ref_thumbnails("ytmusic", "dQw4w9WgXcQ");
        assert_eq!(ok.len(), 1);
        assert_eq!(
            ok[0].url,
            "https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg"
        );
        assert!(ref_thumbnails("spotify", "dQw4w9WgXcQ").is_empty());
        assert!(ref_thumbnails("lan", "dQw4w9WgXcQ").is_empty());
        for bad in [
            "",
            "x",
            "../../a/b/c/d",
            "https://e.example/a",
            "dQw4w9WgXcQ?x=1",
        ] {
            assert!(ref_thumbnails("ytmusic", bad).is_empty(), "{bad}");
        }
    }

    #[test]
    fn mirror_entries_get_covers_and_respect_limit() {
        let store = flowy_store::Store::open_in_memory().unwrap();
        let r = |provider: &str, id: &str| {
            serde_json::json!({
                "kind": "ref", "provider": provider, "id": id, "title": "T",
                "artists": ["A"], "album": null, "duration_ms": null
            })
            .to_string()
        };
        let jsons = vec![
            "not json".to_string(),
            r("ytmusic", "dQw4w9WgXcQ"),
            r("ytmusic", "../../evil"),
            r("spotify", "dQw4w9WgXcQ"),
            r("lan", "dQw4w9WgXcQ"),
            r("ytmusic", "9bZkp7q19f0"),
        ];
        let all = mirror_entries_to_tracks(&store, "h", &jsons, usize::MAX).unwrap();
        // Geçersiz kimlik ("../../evil"), başka sağlayıcı ve `lan` şarkıya dönüşmez.
        let covers: Vec<usize> = all.iter().map(|t| t.thumbnails.len()).collect();
        assert_eq!(covers, [1, 1]);
        let two = mirror_entries_to_tracks(&store, "h", &jsons, 2).unwrap();
        assert_eq!(two.len(), 2);
    }

    #[test]
    fn mirror_refs_need_valid_youtube_ids() {
        let store = flowy_store::Store::open_in_memory().unwrap();
        let r = |provider: &str, id: &str| {
            serde_json::json!({
                "kind": "ref", "provider": provider, "id": id, "title": "T",
                "artists": [], "album": null, "duration_ms": null
            })
            .to_string()
        };
        let host = "11111111-1111-4111-8111-111111111111";
        let local_id = "22222222-2222-4222-8222-222222222222";
        let local = serde_json::json!({"kind": "local", "track_id": local_id}).to_string();
        let jsons = vec![
            r("ytmusic", "dQw4w9WgXcQ"),
            r("ytmusic", "dQw4w9WgXcQ "),
            r("ytmusic", " dQw4w9WgXcQ"),
            r("ytmusic", "https://evil.example/x"),
            r("spotify", "abc"),
            r("lan", "dQw4w9WgXcQ"),
            r("local", "dQw4w9WgXcQ"),
            local,
        ];
        let tracks = mirror_entries_to_tracks(&store, host, &jsons, usize::MAX).unwrap();
        // Yerel parça aynada olmadığından düşer; geçersiz kimlikli ytmusic girdileri de.
        let keys: Vec<String> = tracks
            .iter()
            .map(|t| format!("{}:{}", t.provider, t.id))
            .collect();
        assert_eq!(keys, ["ytmusic:dQw4w9WgXcQ"]);
    }

    #[test]
    fn entry_json_checks_after_stripping_and_keeps_only_allowed_refs() {
        let entry_json_ref = |e: &LanEntry| entry_json(e, &HashSet::new());
        let r = |provider: &str, id: &str| LanEntry::Ref {
            provider: provider.into(),
            id: id.into(),
            title: "T\u{0001}x".into(),
            artists: vec![],
            album: None,
            duration_ms: None,
        };
        // Geçerli: saklanır, başlıktaki denetim karakteri atılır.
        let ok = entry_json_ref(&r("ytmusic", "dQw4w9WgXcQ"))
            .unwrap()
            .unwrap();
        assert!(ok.contains("\"Tx\""), "{ok}");
        // Yalnız denetim karakterinden oluşan değerler boşalır ve atlanır (hata değil).
        assert!(
            entry_json_ref(&r("\u{0001}", "dQw4w9WgXcQ"))
                .unwrap()
                .is_none()
        );
        assert!(entry_json_ref(&r("ytmusic", "\u{0001}")).unwrap().is_none());
        // İzin listesi dışı sağlayıcı, boşluklu ve URL benzeri kimlik atlanır.
        assert!(entry_json_ref(&r("spotify", "abc")).unwrap().is_none());
        assert!(
            entry_json_ref(&r("evil:x", "dQw4w9WgXcQ"))
                .unwrap()
                .is_none()
        );
        assert!(
            entry_json_ref(&r("ytmusic", "dQw4w9WgXcQ "))
                .unwrap()
                .is_none()
        );
        assert!(
            entry_json_ref(&r("ytmusic", "https://e.example/x"))
                .unwrap()
                .is_none()
        );
        // Aşırı uzun alanlar ve geçersiz yerel kimlik hâlâ protokol hatasıdır.
        assert!(entry_json_ref(&r("ytmusic", &"x".repeat(129))).is_err());
        assert!(
            entry_json(
                &LanEntry::Local {
                    track_id: "x".into()
                },
                &HashSet::new()
            )
            .is_err()
        );
    }

    #[test]
    fn local_entries_must_reference_a_track_staged_in_the_same_snapshot() {
        const T1: &str = "11111111-1111-4111-8111-111111111111";
        const T2: &str = "22222222-2222-4222-8222-222222222222";
        let local = |id: &str| LanEntry::Local {
            track_id: id.into(),
        };
        let staged: HashSet<u128> = uuid_key(T1).into_iter().collect();
        // Aynı anlık görüntüde gönderilen parça saklanır; hayalet (gönderilmemiş) sessizce atılır.
        assert!(entry_json(&local(T1), &staged).unwrap().is_some());
        assert!(entry_json(&local(T2), &staged).unwrap().is_none());
        // Büyük/küçük harf farkı aynı parçadır; UUID biçimi dışı hâlâ protokol hatasıdır.
        assert!(
            entry_json(&local(&T1.to_uppercase()), &staged)
                .unwrap()
                .is_some()
        );
        assert!(entry_json(&local("not-a-uuid"), &staged).is_err());
        // Hiç parça gönderilmediyse hiçbir Local girdi kalmaz; başvurular etkilenmez.
        assert!(entry_json(&local(T1), &HashSet::new()).unwrap().is_none());
        let r = LanEntry::Ref {
            provider: "ytmusic".into(),
            id: "dQw4w9WgXcQ".into(),
            title: "T".into(),
            artists: vec![],
            album: None,
            duration_ms: None,
        };
        assert!(entry_json(&r, &HashSet::new()).unwrap().is_some());
        assert_eq!(uuid_key("zz"), None);
        assert_ne!(uuid_key(T1), uuid_key(T2));
    }

    #[test]
    fn staging_keeps_at_most_max_mirror_likes() {
        // Tavan 50 bin (uygulamadaki sınırlı okumayla aynı); sonuncu yer 49 999.
        assert_eq!(MAX_MIRROR_LIKES, 50_000);
        assert!(like_has_room(0));
        assert!(like_has_room(49_999));
        assert!(!like_has_room(50_000));
        assert!(!like_has_room(-1));
        // Liste girdisi tavanı ve mağaza okuma sınırları aynı sabitlerdir.
        assert_eq!(MAX_MIRROR_LIST_ENTRIES, Store::MAX_MIRROR_LIST_ENTRIES);
        assert_eq!(MAX_MIRROR_LIKES, Store::MAX_MIRROR_LIKES);
    }

    #[test]
    fn content_range_parses() {
        assert_eq!(parse_content_range("bytes 5-9/10"), Some((5, 10)));
        assert_eq!(parse_content_range("bytes */10"), None);
    }
}
