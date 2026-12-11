//! Download + signature/hash verification.
//!
//! TOCTOU mitigation: the installer is written into a fresh, randomly named
//! per-run directory (`data_dir/updates/run-XXXXXX`) with `create_new` and a
//! share mode that lets others only read. It is then handed over, without an
//! unlocked gap, to a read-only handle that denies other writers and deletion
//! (Windows). Signature and SHA-256 are computed through that locked handle,
//! which stays open until the app exits. The `--apply-update` helper takes its
//! own lock *before* the app exits and verifies again through it, so the bytes
//! that were verified are the bytes that get executed.
//!
//! Network reads run on a local current-thread tokio runtime: every request
//! and every body chunk is raced against an idle timeout and the caller's
//! [`CancelToken`], so a stalled connection or a cancel aborts the in-flight
//! read immediately. Do not call [`Updater::download`] from async code; use a
//! plain thread or `spawn_blocking`.

use std::fs::{self, File, OpenOptions};
use std::future::Future;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use minisign_verify::{PublicKey, Signature};
use reqwest::StatusCode;
use sha2::{Digest, Sha256};
use tokio::sync::watch;

use crate::Updater;
use crate::error::{Result, UpdateError, short};
use crate::install::VerifiedInstaller;
use crate::keys::{key_for, load_keys};
use crate::net::map_reqwest;
use crate::release::{UpdateInfo, installer_asset_name, version_from_installer_name};
use crate::state::{Pending, UpdateState, safe_name};

/// Hard cap for the installer download.
pub const MAX_INSTALLER_BYTES: u64 = 200 * 1024 * 1024;
/// Hard cap for the `.sig` file.
pub const MAX_SIGNATURE_BYTES: u64 = 64 * 1024;
/// No bytes for this long (or no response headers) aborts the download.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(30);

const INSTALLER_TOTAL_TIMEOUT: Duration = Duration::from_secs(60 * 60);
const CHUNK: usize = 64 * 1024;

/// Cancels a running [`Updater::download`], including a read that is
/// currently waiting for data. Clone it to the thread that may cancel.
#[derive(Debug, Clone)]
pub struct CancelToken(Arc<watch::Sender<bool>>);

impl Default for CancelToken {
    fn default() -> Self {
        Self::new()
    }
}

impl CancelToken {
    /// A fresh, not-cancelled token.
    pub fn new() -> Self {
        Self(Arc::new(watch::channel(false).0))
    }

    /// Requests cancellation (idempotent).
    pub fn cancel(&self) {
        self.0.send_replace(true);
    }

    /// Clears a previous cancellation so the token can be reused for the next
    /// operation. Prefer a fresh token per download; never reset a token while
    /// a download that uses it is still running.
    pub fn reset(&self) {
        self.0.send_replace(false);
    }

    /// Whether [`CancelToken::cancel`] was called.
    pub fn is_cancelled(&self) -> bool {
        *self.0.borrow()
    }
}

/// Download progress reported to the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadEvent {
    /// Bytes written so far; emitted once with `downloaded: 0` at the start.
    Downloading {
        /// Bytes written so far.
        downloaded: u64,
        /// Expected total size (from the release metadata).
        total: u64,
    },
    /// Download finished; signature and hash are being checked.
    Verifying,
}

/// Deletes the run directory on drop unless disarmed.
struct RunDir {
    path: PathBuf,
    armed: bool,
}

impl Drop for RunDir {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

/// Resolves when the token is cancelled (never, if the sender is gone).
async fn cancelled(rx: &mut watch::Receiver<bool>) {
    if rx.wait_for(|c| *c).await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// Runs `fut` unless cancelled first or idle for `limit`.
async fn guarded<T>(
    rx: &mut watch::Receiver<bool>,
    limit: Duration,
    fut: impl Future<Output = T>,
) -> Result<T> {
    tokio::select! {
        biased;
        () = cancelled(rx) => Err(UpdateError::Cancelled),
        r = tokio::time::timeout(limit, fut) => {
            r.map_err(|_| UpdateError::Network("zaman aşımı: sunucudan veri gelmiyor".to_owned()))
        }
    }
}

impl Updater {
    /// Downloads `info.installer` and its signature, verifies them, records
    /// them as the pending install and returns a locked [`VerifiedInstaller`].
    /// On any failure the file and its run directory are deleted first.
    ///
    /// `on_event` gets `Downloading { downloaded: 0, .. }` first, then one
    /// event per chunk, then `Verifying`. Cancel with `cancel`.
    pub fn download(
        &self,
        info: &UpdateInfo,
        cancel: &CancelToken,
        mut on_event: impl FnMut(DownloadEvent),
    ) -> Result<VerifiedInstaller> {
        self.ensure_installable()?;
        let _serial = self.download_lock.lock().unwrap_or_else(|p| p.into_inner());
        // Fail closed before touching the network if no real key is embedded.
        let keys = load_keys(&self.public_keys)?;
        let sig_asset = info
            .signature
            .as_ref()
            .ok_or(UpdateError::SignatureMissing)?;
        let installer = &info.installer;
        let expected_name = installer_asset_name(&info.version);
        if installer.name != expected_name || !safe_name(&installer.name) {
            return Err(UpdateError::InstallerMissing(expected_name));
        }
        if installer.size > MAX_INSTALLER_BYTES {
            return Err(UpdateError::TooLarge {
                limit: MAX_INSTALLER_BYTES,
            });
        }
        if sig_asset.size > MAX_SIGNATURE_BYTES {
            return Err(UpdateError::TooLarge {
                limit: MAX_SIGNATURE_BYTES,
            });
        }
        let sig_url = self.endpoints.parse_checked(&sig_asset.url)?;
        let installer_url = self.endpoints.parse_checked(&installer.url)?;

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let mut rx = cancel.0.subscribe();

        let sig_text = rt.block_on(self.fetch_signature(sig_url, &mut rx))?;
        let signature =
            Signature::decode(sig_text.trim()).map_err(|_| UpdateError::SignatureInvalid)?;
        let public_key = key_for(&keys, &signature).ok_or(UpdateError::SignatureInvalid)?;

        let updates = self.updates_dir()?;
        let mut state = UpdateState::load(&updates);
        cleanup_runs(&updates, state.keep_dir());
        let mut run = RunDir {
            path: tempfile::Builder::new()
                .prefix("run-")
                .tempdir_in(&updates)?
                .keep(),
            armed: true,
        };
        let path = run.path.join(&installer.name);

        let writer = rt.block_on(async {
            match tokio::time::timeout(
                INSTALLER_TOTAL_TIMEOUT,
                self.fetch_installer(installer_url, installer.size, &path, &mut rx, &mut on_event),
            )
            .await
            {
                Ok(r) => r,
                Err(_) => Err(UpdateError::Network("zaman aşımı".to_owned())),
            }
        })?;
        on_event(DownloadEvent::Verifying);
        // Hand-over without an unlocked gap: an intermediate reader keeps the
        // file pinned while the writer closes, then the final read-only lock
        // (no write/delete sharing) is taken before the intermediate closes.
        let bridge = open_shared(&path, SHARE_READ | SHARE_WRITE)?;
        drop(writer);
        let lock = open_locked(&path)?;
        drop(bridge);
        let sha = verify_locked(
            &lock,
            &installer.name,
            Some(installer.size),
            &signature,
            public_key,
            Some(cancel),
        )?;
        if installer.sha256.is_some_and(|expected| expected != sha) {
            return Err(UpdateError::HashMismatch);
        }
        // Keep the signature next to the installer for the helper / restart.
        write_new(&sig_path(&path), sig_text.as_bytes())?;

        let run_dir_name = run
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_owned();
        state.drop_pending(&updates);
        state.pending = Some(Pending {
            version: info.version.to_string(),
            run_dir: run_dir_name,
            file: installer.name.clone(),
            sha256: hex(&sha),
        });
        state.save(&updates)?;

        run.armed = false;
        Ok(VerifiedInstaller::new(
            path,
            run.path.clone(),
            updates,
            info.version.clone(),
            lock,
        ))
    }

    async fn fetch_signature(
        &self,
        url: reqwest::Url,
        rx: &mut watch::Receiver<bool>,
    ) -> Result<String> {
        let mut resp = guarded(rx, self.idle_timeout, self.async_client.get(url).send())
            .await?
            .map_err(map_reqwest)?;
        if resp.status() == StatusCode::NOT_FOUND {
            return Err(UpdateError::SignatureMissing);
        }
        if !resp.status().is_success() {
            return Err(UpdateError::HttpStatus(resp.status().as_u16()));
        }
        let mut body = Vec::new();
        while let Some(chunk) = guarded(rx, self.idle_timeout, resp.chunk())
            .await?
            .map_err(map_reqwest)?
        {
            body.extend_from_slice(&chunk);
            if body.len() as u64 > MAX_SIGNATURE_BYTES {
                return Err(UpdateError::TooLarge {
                    limit: MAX_SIGNATURE_BYTES,
                });
            }
        }
        String::from_utf8(body).map_err(|_| UpdateError::SignatureInvalid)
    }

    async fn fetch_installer(
        &self,
        url: reqwest::Url,
        size: u64,
        path: &Path,
        rx: &mut watch::Receiver<bool>,
        on_event: &mut impl FnMut(DownloadEvent),
    ) -> Result<File> {
        let mut resp = guarded(rx, self.idle_timeout, self.async_client.get(url).send())
            .await?
            .map_err(map_reqwest)?;
        if !resp.status().is_success() {
            return Err(UpdateError::HttpStatus(resp.status().as_u16()));
        }
        if resp
            .content_length()
            .is_some_and(|l| l > MAX_INSTALLER_BYTES)
        {
            return Err(UpdateError::TooLarge {
                limit: MAX_INSTALLER_BYTES,
            });
        }
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // Others may read, but not write, rename or delete while we write.
            opts.share_mode(SHARE_READ);
        }
        let mut file = opts.open(path)?;
        let mut written: u64 = 0;
        on_event(DownloadEvent::Downloading {
            downloaded: 0,
            total: size,
        });
        while let Some(chunk) = guarded(rx, self.idle_timeout, resp.chunk())
            .await?
            .map_err(map_reqwest)?
        {
            written += chunk.len() as u64;
            if written > MAX_INSTALLER_BYTES {
                return Err(UpdateError::TooLarge {
                    limit: MAX_INSTALLER_BYTES,
                });
            }
            if written > size {
                return Err(UpdateError::SizeMismatch);
            }
            file.write_all(&chunk)?;
            on_event(DownloadEvent::Downloading {
                downloaded: written,
                total: size,
            });
        }
        if written != size {
            return Err(UpdateError::SizeMismatch);
        }
        file.sync_all()?;
        Ok(file)
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut f = OpenOptions::new().write(true).create_new(true).open(path)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    Ok(())
}

pub(crate) fn sig_path(installer: &Path) -> PathBuf {
    let mut s = installer.as_os_str().to_owned();
    s.push(crate::release::SIGNATURE_SUFFIX);
    PathBuf::from(s)
}

const SHARE_READ: u32 = 0x1;
const SHARE_WRITE: u32 = 0x2;

/// Opens `path` read-only with the given Windows share mode.
fn open_shared(path: &Path, share: u32) -> Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.share_mode(share);
    }
    #[cfg(not(windows))]
    let _ = share;
    Ok(opts.open(path)?)
}

/// Opens a file read-only, denying other writers and deletion.
pub(crate) fn open_locked(path: &Path) -> Result<File> {
    open_shared(path, SHARE_READ)
}

/// Verifies the signature (and the `file:<name>` binding) of the bytes behind
/// `file`, read from the start. Returns their SHA-256.
fn verify_locked(
    file: &File,
    name: &str,
    expected_size: Option<u64>,
    signature: &Signature,
    public_key: &PublicKey,
    cancel: Option<&CancelToken>,
) -> Result<[u8; 32]> {
    let mut verifier = public_key
        .verify_stream(signature)
        .map_err(|_| UpdateError::SignatureInvalid)?;
    let mut sha = Sha256::new();
    let mut reader = file;
    let mut buf = vec![0u8; CHUNK];
    let mut total: u64 = 0;
    loop {
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return Err(UpdateError::Cancelled);
        }
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > MAX_INSTALLER_BYTES {
            return Err(UpdateError::TooLarge {
                limit: MAX_INSTALLER_BYTES,
            });
        }
        verifier.update(&buf[..n]);
        sha.update(&buf[..n]);
    }
    if expected_size.is_some_and(|s| s != total) {
        return Err(UpdateError::SizeMismatch);
    }
    verifier
        .finalize()
        .map_err(|_| UpdateError::SignatureInvalid)?;
    // The trusted comment is covered by the signature; binding it to the
    // expected file name (which embeds the version) blocks serving an older,
    // validly signed installer under a newer release tag.
    let wanted = format!("file:{name}");
    if !signature
        .trusted_comment()
        .split_whitespace()
        .any(|t| t == wanted)
    {
        return Err(UpdateError::SignatureWrongFile);
    }
    Ok(sha.finalize().into())
}

/// Re-verifies an installer already on disk through an existing lock, using
/// the `<installer>.sig` stored next to it. Returns its version and SHA-256.
pub(crate) fn verify_on_disk<S: AsRef<str>>(
    lock: &File,
    path: &Path,
    keys: &[S],
) -> Result<(semver::Version, [u8; 32])> {
    let keys = load_keys(keys)?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or(UpdateError::SignatureInvalid)?;
    let version = version_from_installer_name(name)
        .ok_or_else(|| UpdateError::InstallerMissing(short(name)))?;
    let mut sig_text = String::new();
    File::open(sig_path(path))
        .map_err(|_| UpdateError::SignatureMissing)?
        .take(MAX_SIGNATURE_BYTES + 1)
        .read_to_string(&mut sig_text)
        .map_err(|_| UpdateError::SignatureInvalid)?;
    if sig_text.len() as u64 > MAX_SIGNATURE_BYTES {
        return Err(UpdateError::TooLarge {
            limit: MAX_SIGNATURE_BYTES,
        });
    }
    let signature =
        Signature::decode(sig_text.trim()).map_err(|_| UpdateError::SignatureInvalid)?;
    let key = key_for(&keys, &signature).ok_or(UpdateError::SignatureInvalid)?;
    let sha = verify_locked(lock, name, None, &signature, key, None)?;
    Ok((version, sha))
}

pub(crate) fn parse_hex32(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

/// Best-effort removal of leftover `run-*` directories except `keep` (the
/// pending install). Directories whose installer is locked or running survive.
pub(crate) fn cleanup_runs(updates: &Path, keep: Option<&str>) {
    let Ok(entries) = fs::read_dir(updates) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("run-")
            && Some(name.as_ref()) != keep
            && entry.file_type().is_ok_and(|t| t.is_dir())
        {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}
