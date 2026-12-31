//! Self-update for Flowy on Windows.
//!
//! Flow: [`Updater::check`] asks the GitHub releases API for the newest stable
//! release, [`Updater::download`] fetches the NSIS installer and its detached
//! minisign signature, verifies both against the public key compiled into the
//! binary, and returns a [`VerifiedInstaller`] that stays locked until it is
//! launched (now, or when the app exits).
//!
//! Why the releases API instead of a `latest.json` asset: GitHub filters out
//! drafts and prereleases server-side, the response carries an ETag (a `304`
//! skips the body; GitHub only exempts 304s from the rate limit for
//! authenticated calls, so the schedule itself keeps us far below the 60 req/h
//! unauthenticated limit: startup + every 6 h) and per-asset
//! size + SHA-256 digests, and no extra file has to be maintained per release.
//! Authenticity never relies on that metadata: only the signature counts.

#![deny(missing_docs)]

pub mod android;
mod error;
mod install;
mod keys;
mod net;
pub mod policy;
mod portable;
mod release;
mod state;
mod verify;

#[cfg(test)]
mod tests;

use std::borrow::Cow;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use reqwest::StatusCode;
use reqwest::header::{ACCEPT, ETAG, IF_NONE_MATCH};
use serde::{Deserialize, Serialize};

use error::short;
pub use error::{Result, UpdateError};
pub use install::{
    APPLY_UPDATE_ARG, EXIT_DEADLINE, HELPER_EXE_NAME, HELPER_RUNTIME_DLLS, INSTALLER_UI_ARG,
    INSTALLER_WAIT_LIMIT, InstallerUi, LaunchError, LaunchedInstaller, NSIS_PASSIVE_ARG,
    NSIS_SILENT_ARG, RESTART_ARG, VerifiedInstaller, WAIT_PID_ARG, apply_pending_update_and_exit,
    cleanup_stale_downloads, installer_args,
};
pub use keys::{EMBEDDED_PUBLIC_KEYS, REVOKED_PUBLIC_KEYS, is_revoked_public_key};
pub use net::{ALLOWED_HOSTS, LATEST_RELEASE_API};
pub use policy::{InstallMode, UpdatePolicy};
pub use portable::{InstallKind, PORTABLE_MARKER, UNINSTALL_KEY};
pub use release::{
    CheckOutcome, INSTALLER_NAME_PATTERN, MAX_NOTES_BYTES, RELEASE_PAGE_PREFIX, ReleaseAsset,
    SIGNATURE_SUFFIX, UpdateInfo, installer_asset_name,
};
pub use semver::Version;
pub use state::{FAILED_INSTALL_BACKOFF, INSTALL_GRACE, MAX_TRANSIENT_RETRIES};
pub use verify::{
    CancelToken, DownloadEvent, IDLE_TIMEOUT, MAX_INSTALLER_BYTES, MAX_SIGNATURE_BYTES,
};

use net::{Endpoints, build_async_client, build_client, map_reqwest};
use release::{GithubRelease, evaluate};
use state::{UpdateState, now_unix};

const METADATA_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_METADATA_BYTES: u64 = 1024 * 1024;

/// `true` when at least one real (parsable, non-placeholder, non-revoked)
/// update key is embedded. The committed `keys/flowy-update.pub` is a
/// placeholder until `scripts/release/gen-update-key.ps1` is run. The UI can
/// hide update controls when this is `false`.
pub fn signing_key_configured() -> bool {
    keys::load_keys(EMBEDDED_PUBLIC_KEYS).is_ok()
}

/// ETag + last release body, so a `304 Not Modified` can be answered locally.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ReleaseCache {
    etag: String,
    release: GithubRelease,
}

/// Update client. Cheap to share behind an `Arc`; all methods are blocking,
/// call them from a worker thread, never from the UI thread.
pub struct Updater {
    current: Version,
    data_dir: PathBuf,
    endpoints: Endpoints,
    client: reqwest::blocking::Client,
    async_client: reqwest::Client,
    idle_timeout: Duration,
    public_keys: Vec<Cow<'static, str>>,
    cache: Mutex<Option<ReleaseCache>>,
    /// Serialises downloads so stale-run cleanup never races a live one.
    download_lock: Mutex<()>,
    install_kind: InstallKind,
}

impl Updater {
    /// `current_version` is the running app's `env!("CARGO_PKG_VERSION")`;
    /// `data_dir` is the app data directory (downloads go to `data_dir/updates`).
    ///
    /// `data_dir` must be a per-user location: on Windows it has to live
    /// under `%LOCALAPPDATA%` (e.g. `%LOCALAPPDATA%\Flowy`), otherwise
    /// [`UpdateError::InvalidDataDir`]. Run directories inherit that folder's
    /// ACL (user, SYSTEM, Administrators), so other standard users cannot
    /// plant files next to the installer; no extra ACL is set.
    ///
    /// The deployment is detected here ([`InstallKind::detect`]); a portable
    /// copy can [`Self::check`] but not download or install.
    pub fn new(current_version: &str, data_dir: impl Into<PathBuf>) -> Result<Self> {
        let data_dir = data_dir.into();
        install::check_data_dir(&data_dir)?;
        Self::with_config_kind(
            current_version,
            data_dir,
            Endpoints::github(),
            EMBEDDED_PUBLIC_KEYS
                .iter()
                .map(|k| Cow::Borrowed(*k))
                .collect(),
            InstallKind::detect(),
        )
    }

    /// AppImage yalnız sürüm bilgisini okur. Kurulum durumu ve imza anahtarı gerekmez.
    #[cfg(target_os = "linux")]
    pub fn appimage(current_version: &str) -> Result<Self> {
        Self::with_config_kind(
            current_version,
            PathBuf::new(),
            Endpoints::github(),
            Vec::new(),
            InstallKind::Portable,
        )
    }

    /// AppImage için yeni sürüm var mı diye bakar; hiçbir şey indirmez, diske yazmaz.
    #[cfg(target_os = "linux")]
    pub fn check_appimage(&self) -> Result<CheckOutcome> {
        self.check_remote()
    }

    /// How the running app was deployed. For [`InstallKind::Portable`] the UI
    /// shows new versions as plain text and offers no download/install.
    ///
    /// A portable copy is read-only for update state: it never reconciles,
    /// cleans up or writes `data_dir/updates` (an installed copy may share
    /// that dir). The UI should keep the release cache and last-check time
    /// in memory only for it.
    pub fn install_kind(&self) -> InstallKind {
        self.install_kind
    }

    /// Fails for a portable copy.
    pub(crate) fn ensure_installable(&self) -> Result<()> {
        match self.install_kind {
            InstallKind::Installed => Ok(()),
            InstallKind::Portable => Err(UpdateError::PortableUnsupported),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_config(
        current_version: &str,
        data_dir: PathBuf,
        endpoints: Endpoints,
        public_keys: Vec<Cow<'static, str>>,
    ) -> Result<Self> {
        Self::with_config_kind(
            current_version,
            data_dir,
            endpoints,
            public_keys,
            InstallKind::Installed,
        )
    }

    pub(crate) fn with_config_kind(
        current_version: &str,
        data_dir: PathBuf,
        endpoints: Endpoints,
        public_keys: Vec<Cow<'static, str>>,
        install_kind: InstallKind,
    ) -> Result<Self> {
        let mut current = Version::parse(current_version.trim()).map_err(|_| {
            UpdateError::InvalidMetadata(short(format!(
                "geçersiz uygulama sürümü: {current_version}"
            )))
        })?;
        current.build = semver::BuildMetadata::EMPTY;
        let client = build_client(&endpoints)?;
        let async_client = build_async_client(&endpoints)?;
        let updater = Self {
            current,
            data_dir,
            endpoints,
            client,
            async_client,
            idle_timeout: verify::IDLE_TIMEOUT,
            public_keys,
            cache: Mutex::new(None),
            download_lock: Mutex::new(()),
            install_kind,
        };
        updater.reconcile_state();
        Ok(updater)
    }

    /// Settles the persisted state against the running version: a finished
    /// install clears it, a launched-but-not-applied one becomes "failed"
    /// (backed off for [`FAILED_INSTALL_BACKOFF`]), stale pending files go.
    fn reconcile_state(&self) {
        // Portable: read-only, the state belongs to the installed copy.
        if self.install_kind == InstallKind::Portable {
            return;
        }
        let updates = self.data_dir.join(install::UPDATES_DIR);
        if !updates.is_dir() {
            return;
        }
        let mut st = UpdateState::load(&updates);
        if st.reconcile(&self.current, now_unix(), &updates) {
            let _ = st.save(&updates);
        }
    }

    /// `data_dir/updates`, created if missing; refuses links.
    pub(crate) fn updates_dir(&self) -> Result<PathBuf> {
        let updates = self.data_dir.join(install::UPDATES_DIR);
        std::fs::create_dir_all(&updates)?;
        // A junction/symlink here could redirect the run dir elsewhere.
        for dir in [&self.data_dir, &updates] {
            if std::fs::symlink_metadata(dir)?.file_type().is_symlink() {
                return Err(UpdateError::InvalidDataDir);
            }
        }
        Ok(updates)
    }

    /// Returns the installer downloaded in an earlier session (e.g. "install
    /// on exit" that never ran because the app crashed), after locking it and
    /// verifying its signature and SHA-256 again. Invalid or outdated files are
    /// deleted and `Ok(None)` is returned. Call at startup, before
    /// [`cleanup_stale_downloads`].
    ///
    /// A portable copy gets [`UpdateError::PortableUnsupported`].
    pub fn resume_pending(&self) -> Result<Option<VerifiedInstaller>> {
        self.ensure_installable()?;
        // A missing key is a configuration problem, not a bad file.
        keys::load_keys(&self.public_keys)?;
        let updates = self.updates_dir()?;
        let mut st = UpdateState::load(&updates);
        let Some(pending) = st.pending.clone() else {
            return Ok(None);
        };
        let now = now_unix();
        let usable = pending
            .version()
            .is_some_and(|v| v > self.current && st.deferred_until(&v, now).is_none());
        let path = pending.path(&updates).filter(|_| usable);
        let verified = path.as_ref().and_then(|path| {
            let lock = verify::open_locked(path).ok()?;
            let (version, sha) = verify::verify_on_disk(&lock, path, &self.public_keys).ok()?;
            let expected = verify::parse_hex32(&pending.sha256)?;
            (sha == expected && Some(&version) == pending.version().as_ref())
                .then_some((lock, version))
        });
        match (verified, path) {
            (Some((lock, version)), Some(path)) => {
                let run_dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
                Ok(Some(VerifiedInstaller::new(
                    path, run_dir, updates, version, lock,
                )))
            }
            _ => {
                st.drop_pending(&updates);
                let _ = st.save(&updates);
                Ok(None)
            }
        }
    }

    /// Version this updater compares against.
    pub fn current_version(&self) -> &Version {
        &self.current
    }

    /// Serialized ETag + last release, for [`policy::SETTING_CACHE`].
    /// `None` until a check has succeeded.
    pub fn cache_snapshot(&self) -> Option<String> {
        let guard = self.cache.lock().unwrap_or_else(|p| p.into_inner());
        guard.as_ref().and_then(|c| serde_json::to_string(c).ok())
    }

    /// Restores a snapshot from [`Updater::cache_snapshot`]. Invalid input is
    /// ignored (returns `false`) and simply costs one full request.
    pub fn restore_cache(&self, snapshot: &str) -> bool {
        match serde_json::from_str::<ReleaseCache>(snapshot) {
            Ok(c) => {
                *self.cache.lock().unwrap_or_else(|p| p.into_inner()) = Some(c);
                true
            }
            Err(_) => false,
        }
    }

    /// Asks GitHub for the latest stable release (one API request, conditional
    /// on the cached ETag). Drafts, prereleases and pre-release tags are ignored.
    ///
    /// With the placeholder key this returns [`UpdateError::KeyNotConfigured`]
    /// without any network access.
    pub fn check(&self) -> Result<CheckOutcome> {
        keys::load_keys(&self.public_keys)?;
        let outcome = self.check_remote()?;
        let CheckOutcome::Available(info) = &outcome else {
            return Ok(outcome);
        };
        // The installed copy's back-off does not apply to a portable one.
        if self.install_kind == InstallKind::Portable {
            return Ok(outcome);
        }
        let updates = self.data_dir.join(install::UPDATES_DIR);
        let st = UpdateState::load(&updates);
        Ok(match st.deferred_until(&info.version, now_unix()) {
            Some(retry_after_unix) => CheckOutcome::Deferred {
                version: info.version.clone(),
                retry_after_unix,
            },
            None => outcome,
        })
    }

    fn evaluate_release(&self, release: &GithubRelease) -> Result<CheckOutcome> {
        #[cfg(target_os = "linux")]
        if self.public_keys.is_empty() && self.install_kind == InstallKind::Portable {
            if release.draft || release.prerelease {
                return Ok(CheckOutcome::UpToDate { latest: None });
            }
            let version = release::parse_tag(&release.tag_name)?;
            if version.pre.is_empty() && version > self.current {
                return Ok(CheckOutcome::NotYetAvailable { version });
            }
            return Ok(CheckOutcome::UpToDate {
                latest: Some(version),
            });
        }
        evaluate(release, &self.current)
    }

    fn check_remote(&self) -> Result<CheckOutcome> {
        let url = self.endpoints.parse_checked(&self.endpoints.api_url)?;
        let cached_etag = self
            .cache
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(|c| c.etag.clone());
        let mut req = self
            .client
            .get(url)
            .timeout(METADATA_TIMEOUT)
            .header(ACCEPT, "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28");
        if let Some(etag) = &cached_etag {
            req = req.header(IF_NONE_MATCH, etag);
        }
        let resp = req.send().map_err(map_reqwest)?;
        let status = resp.status();

        if status == StatusCode::NOT_MODIFIED {
            let guard = self.cache.lock().unwrap_or_else(|p| p.into_inner());
            return match guard.as_ref() {
                Some(c) => self.evaluate_release(&c.release),
                None => Err(UpdateError::InvalidMetadata(
                    "önbellek olmadan 304 yanıtı".to_owned(),
                )),
            };
        }
        if status == StatusCode::NOT_FOUND {
            // No stable release published yet.
            return Ok(CheckOutcome::UpToDate { latest: None });
        }
        if status == StatusCode::TOO_MANY_REQUESTS
            || (status == StatusCode::FORBIDDEN && is_rate_limited(resp.headers()))
        {
            let header = |name: &str| {
                resp.headers()
                    .get(name)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.trim().parse::<u64>().ok())
            };
            return Err(UpdateError::RateLimited {
                reset_unix: header("x-ratelimit-reset"),
                retry_after_secs: header("retry-after"),
            });
        }
        if !status.is_success() {
            return Err(UpdateError::HttpStatus(status.as_u16()));
        }

        let etag = resp
            .headers()
            .get(ETAG)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let mut body = Vec::new();
        resp.take(MAX_METADATA_BYTES + 1)
            .read_to_end(&mut body)
            .map_err(|e| UpdateError::Network(short(e.to_string())))?;
        if body.len() as u64 > MAX_METADATA_BYTES {
            return Err(UpdateError::TooLarge {
                limit: MAX_METADATA_BYTES,
            });
        }
        let release: GithubRelease = serde_json::from_slice(&body)
            .map_err(|e| UpdateError::InvalidMetadata(short(e.to_string())))?;
        let outcome = self.evaluate_release(&release)?;
        *self.cache.lock().unwrap_or_else(|p| p.into_inner()) =
            etag.map(|etag| ReleaseCache { etag, release });
        Ok(outcome)
    }
}

fn is_rate_limited(headers: &reqwest::header::HeaderMap) -> bool {
    headers
        .get("x-ratelimit-remaining")
        .is_some_and(|v| v.as_bytes() == b"0")
        || headers.contains_key("retry-after")
}
