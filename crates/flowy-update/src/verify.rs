//! Download + signature/hash verification.
//!
//! TOCTOU mitigation: the installer is written into a fresh, randomly named
//! per-run directory (`data_dir/updates/run-XXXXXX`) with `create_new`, then
//! closed and reopened read-only with a share mode that denies other writers
//! and deletion (Windows). Signature and SHA-256 are computed through that
//! locked handle, and the handle stays open inside [`VerifiedInstaller`] until
//! the installer process has been created from the same full path. The bytes
//! that were verified are therefore the bytes that get executed.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use minisign_verify::{PublicKey, Signature};
use reqwest::StatusCode;
use sha2::{Digest, Sha256};

use crate::Updater;
use crate::error::{Result, UpdateError, short};
use crate::install::{UPDATES_DIR, VerifiedInstaller};
use crate::net::map_reqwest;
use crate::release::{ReleaseAsset, UpdateInfo, installer_asset_name};

/// Hard cap for the installer download.
pub const MAX_INSTALLER_BYTES: u64 = 200 * 1024 * 1024;
/// Hard cap for the `.sig` file.
pub const MAX_SIGNATURE_BYTES: u64 = 64 * 1024;

const SIGNATURE_TIMEOUT: Duration = Duration::from_secs(30);
const INSTALLER_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const CHUNK: usize = 64 * 1024;

/// Progress report passed to the download callback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DownloadProgress {
    /// Bytes written so far.
    pub downloaded: u64,
    /// Expected total size (from the release metadata).
    pub total: u64,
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

fn safe_file_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+'))
}

impl Updater {
    /// Downloads `info.installer` and its signature, verifies them and returns
    /// a locked [`VerifiedInstaller`]. On any verification failure the file
    /// and its run directory are deleted before the error is returned.
    ///
    /// `on_progress` is called after every chunk; return `false` to cancel.
    pub fn download(
        &self,
        info: &UpdateInfo,
        mut on_progress: impl FnMut(DownloadProgress) -> bool,
    ) -> Result<VerifiedInstaller> {
        let _serial = self.download_lock.lock().unwrap_or_else(|p| p.into_inner());
        // Fail closed before touching the network if no real key is embedded.
        let keys = crate::keys::load_keys(&self.public_keys)?;
        let sig_asset = info
            .signature
            .as_ref()
            .ok_or(UpdateError::SignatureMissing)?;
        let installer = &info.installer;
        let expected_name = installer_asset_name(&info.version);
        if installer.name != expected_name || !safe_file_name(&installer.name) {
            return Err(UpdateError::InstallerMissing(expected_name));
        }
        if installer.size > MAX_INSTALLER_BYTES {
            return Err(UpdateError::TooLarge {
                limit: MAX_INSTALLER_BYTES,
            });
        }

        let signature = self.fetch_signature(sig_asset)?;
        let public_key =
            crate::keys::key_for(&keys, &signature).ok_or(UpdateError::SignatureInvalid)?;

        let updates = self.data_dir.join(UPDATES_DIR);
        fs::create_dir_all(&updates)?;
        // A junction/symlink here could redirect the run dir elsewhere.
        for dir in [&self.data_dir, &updates] {
            if fs::symlink_metadata(dir)?.file_type().is_symlink() {
                return Err(UpdateError::InvalidDataDir);
            }
        }
        cleanup_runs(&updates);
        let mut run = RunDir {
            path: tempfile::Builder::new()
                .prefix("run-")
                .tempdir_in(&updates)?
                .keep(),
            armed: true,
        };
        let path = run.path.join(&installer.name);

        let writer = self.fetch_installer(installer, &path, &mut on_progress)?;
        // Hand-over without an unlocked gap: an intermediate reader keeps the
        // file pinned while the writer closes, then the final read-only lock
        // (no write/delete sharing) is taken before the intermediate closes.
        let bridge = open_shared(&path, SHARE_READ | SHARE_WRITE)?;
        drop(writer);
        let lock = open_locked(&path)?;
        drop(bridge);
        verify_locked(&lock, installer, &signature, public_key)?;

        run.armed = false;
        Ok(VerifiedInstaller::new(
            path,
            run.path.clone(),
            info.version.clone(),
            lock,
        ))
    }

    fn fetch_signature(&self, asset: &ReleaseAsset) -> Result<Signature> {
        if asset.size > MAX_SIGNATURE_BYTES {
            return Err(UpdateError::TooLarge {
                limit: MAX_SIGNATURE_BYTES,
            });
        }
        let url = self.endpoints.parse_checked(&asset.url)?;
        let resp = self
            .client
            .get(url)
            .timeout(SIGNATURE_TIMEOUT)
            .send()
            .map_err(map_reqwest)?;
        if resp.status() == StatusCode::NOT_FOUND {
            return Err(UpdateError::SignatureMissing);
        }
        if !resp.status().is_success() {
            return Err(UpdateError::HttpStatus(resp.status().as_u16()));
        }
        let mut body = Vec::new();
        resp.take(MAX_SIGNATURE_BYTES + 1)
            .read_to_end(&mut body)
            .map_err(|e| UpdateError::Network(short(e.to_string())))?;
        if body.len() as u64 > MAX_SIGNATURE_BYTES {
            return Err(UpdateError::TooLarge {
                limit: MAX_SIGNATURE_BYTES,
            });
        }
        let text = String::from_utf8(body).map_err(|_| UpdateError::SignatureInvalid)?;
        Signature::decode(text.trim()).map_err(|_| UpdateError::SignatureInvalid)
    }

    fn fetch_installer(
        &self,
        asset: &ReleaseAsset,
        path: &Path,
        on_progress: &mut impl FnMut(DownloadProgress) -> bool,
    ) -> Result<File> {
        let url = self.endpoints.parse_checked(&asset.url)?;
        let mut resp = self
            .client
            .get(url)
            .timeout(INSTALLER_TIMEOUT)
            .send()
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
        let mut buf = vec![0u8; CHUNK];
        let mut written: u64 = 0;
        loop {
            let n = resp
                .read(&mut buf)
                .map_err(|e| UpdateError::Network(short(e.to_string())))?;
            if n == 0 {
                break;
            }
            written += n as u64;
            if written > MAX_INSTALLER_BYTES {
                return Err(UpdateError::TooLarge {
                    limit: MAX_INSTALLER_BYTES,
                });
            }
            if written > asset.size {
                return Err(UpdateError::SizeMismatch);
            }
            file.write_all(&buf[..n])?;
            let keep_going = on_progress(DownloadProgress {
                downloaded: written,
                total: asset.size,
            });
            if !keep_going {
                return Err(UpdateError::Cancelled);
            }
        }
        if written != asset.size {
            return Err(UpdateError::SizeMismatch);
        }
        file.sync_all()?;
        Ok(file)
    }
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

/// Reopens the downloaded file read-only, denying other writers and deletion.
pub(crate) fn open_locked(path: &Path) -> Result<File> {
    open_shared(path, SHARE_READ)
}

fn verify_locked(
    file: &File,
    asset: &ReleaseAsset,
    signature: &Signature,
    public_key: &PublicKey,
) -> Result<()> {
    let mut verifier = public_key
        .verify_stream(signature)
        .map_err(|_| UpdateError::SignatureInvalid)?;
    let mut sha = Sha256::new();
    let mut reader = file;
    let mut buf = vec![0u8; CHUNK];
    let mut total: u64 = 0;
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        verifier.update(&buf[..n]);
        sha.update(&buf[..n]);
    }
    if total != asset.size {
        return Err(UpdateError::SizeMismatch);
    }
    verifier
        .finalize()
        .map_err(|_| UpdateError::SignatureInvalid)?;
    // The trusted comment is covered by the signature; binding it to the
    // expected file name (which embeds the version) blocks serving an older,
    // validly signed installer under a newer release tag.
    let wanted = format!("file:{}", asset.name);
    if !signature
        .trusted_comment()
        .split_whitespace()
        .any(|t| t == wanted)
    {
        return Err(UpdateError::SignatureWrongFile);
    }
    if let Some(expected) = asset.sha256 {
        let actual: [u8; 32] = sha.finalize().into();
        if actual != expected {
            return Err(UpdateError::HashMismatch);
        }
    }
    Ok(())
}

/// Best-effort removal of leftover `run-*` directories. Directories whose
/// installer is still locked (pending on-exit install) or running survive.
pub(crate) fn cleanup_runs(updates: &Path) {
    let Ok(entries) = fs::read_dir(updates) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name.to_string_lossy().starts_with("run-") && entry.file_type().is_ok_and(|t| t.is_dir())
        {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}
