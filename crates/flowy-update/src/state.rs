//! Small persisted state under `data_dir/updates/state.json`: the verified
//! download waiting to be installed, the last install attempt, and a version
//! that failed to apply. The file is untrusted input: any parse problem means
//! "empty state", names are validated, and only the app (never the
//! `--apply-update` helper) writes it.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use semver::Version;
use serde::{Deserialize, Serialize};

const STATE_FILE: &str = "state.json";
const MAX_STATE_BYTES: u64 = 64 * 1024;

/// After launching an install, the same version is neither offered nor
/// launched again for this long (the installer may still be running).
pub const INSTALL_GRACE: Duration = Duration::from_secs(10 * 60);
/// A version that was launched but did not apply is not offered again for
/// this long.
pub const FAILED_INSTALL_BACKOFF: Duration = Duration::from_secs(24 * 60 * 60);

pub(crate) fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// A verified installer kept for a later (or post-restart) install.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Pending {
    pub version: String,
    /// Directory name under `updates/` (`run-…`).
    pub run_dir: String,
    /// Installer file name inside `run_dir`.
    pub file: String,
    /// Lower-case hex SHA-256 of the verified bytes.
    pub sha256: String,
}

/// A version together with a unix timestamp.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Stamp {
    pub version: String,
    pub at: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct UpdateState {
    #[serde(default)]
    pub pending: Option<Pending>,
    #[serde(default)]
    pub attempt: Option<Stamp>,
    #[serde(default)]
    pub failed: Option<Stamp>,
}

pub(crate) fn safe_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+'))
}

impl Pending {
    /// Validated path of the pending installer, if the names are sane.
    pub fn path(&self, updates: &Path) -> Option<PathBuf> {
        (self.run_dir.starts_with("run-") && safe_name(&self.run_dir) && safe_name(&self.file))
            .then(|| updates.join(&self.run_dir).join(&self.file))
    }

    pub fn version(&self) -> Option<Version> {
        Version::parse(&self.version).ok()
    }
}

impl Stamp {
    pub fn version(&self) -> Option<Version> {
        Version::parse(&self.version).ok()
    }
}

impl UpdateState {
    pub fn load(updates: &Path) -> Self {
        let path = updates.join(STATE_FILE);
        let Ok(meta) = fs::symlink_metadata(&path) else {
            return Self::default();
        };
        if !meta.is_file() || meta.len() > MAX_STATE_BYTES {
            return Self::default();
        }
        fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    /// Atomic replace (write temp + rename). Errors are returned but callers
    /// treat state as best-effort.
    pub fn save(&self, updates: &Path) -> std::io::Result<()> {
        fs::create_dir_all(updates)?;
        let tmp = updates.join(format!("{STATE_FILE}.tmp"));
        {
            let mut f = fs::File::create(&tmp)?;
            f.write_all(&serde_json::to_vec(self).map_err(std::io::Error::other)?)?;
            f.sync_all()?;
        }
        fs::rename(&tmp, updates.join(STATE_FILE))
    }

    /// Name of the run dir that must survive cleanup.
    pub fn keep_dir(&self) -> Option<&str> {
        self.pending
            .as_ref()
            .filter(|p| p.run_dir.starts_with("run-") && safe_name(&p.run_dir))
            .map(|p| p.run_dir.as_str())
    }

    /// Resolves attempts/pending against the running version. Returns `true`
    /// if anything changed. Removes run dirs that became useless.
    pub fn reconcile(&mut self, current: &Version, now: u64, updates: &Path) -> bool {
        let before = self.clone();
        if let Some(attempt) = self.attempt.clone() {
            match attempt.version() {
                Some(v) if *current >= v => {
                    // Install applied.
                    self.attempt = None;
                    self.failed = None;
                }
                Some(_) if now.saturating_sub(attempt.at) > INSTALL_GRACE.as_secs() => {
                    // Launched, grace elapsed, still old version: failed.
                    self.failed = Some(attempt);
                    self.attempt = None;
                    self.drop_pending(updates);
                }
                Some(_) => {}
                None => self.attempt = None,
            }
        }
        if let Some(p) = &self.pending
            && p.version().is_none_or(|v| v <= *current)
        {
            self.drop_pending(updates);
        }
        if let Some(f) = &self.failed
            && f.version().is_none_or(|v| v <= *current)
        {
            self.failed = None;
        }
        *self != before
    }

    pub fn drop_pending(&mut self, updates: &Path) {
        if let Some(p) = self.pending.take()
            && let Some(path) = p.path(updates)
            && let Some(dir) = path.parent()
        {
            let _ = fs::remove_dir_all(dir);
        }
    }

    /// If `version` must not be offered now, the unix time when it may be.
    pub fn deferred_until(&self, version: &Version, now: u64) -> Option<u64> {
        let matches = |s: &Stamp| s.version().as_ref() == Some(version);
        if let Some(a) = self.attempt.as_ref().filter(|a| matches(a)) {
            let until = a.at.saturating_add(INSTALL_GRACE.as_secs());
            if now < until {
                return Some(until);
            }
        }
        if let Some(f) = self.failed.as_ref().filter(|f| matches(f)) {
            let until = f.at.saturating_add(FAILED_INSTALL_BACKOFF.as_secs());
            if now < until {
                return Some(until);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    #[test]
    fn garbage_state_is_empty() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join(STATE_FILE), b"{not json").unwrap();
        assert_eq!(UpdateState::load(tmp.path()), UpdateState::default());
        let st = UpdateState {
            pending: Some(Pending {
                version: "0.2.0".into(),
                run_dir: "..".into(),
                file: "x.exe".into(),
                sha256: String::new(),
            }),
            ..Default::default()
        };
        assert_eq!(st.keep_dir(), None);
        assert_eq!(st.pending.unwrap().path(tmp.path()), None);
    }

    #[test]
    fn attempt_lifecycle() {
        let tmp = tempfile::tempdir().unwrap();
        let attempt = Stamp {
            version: "0.2.0".into(),
            at: 1000,
        };
        let mut st = UpdateState {
            attempt: Some(attempt.clone()),
            ..Default::default()
        };
        // Within grace: deferred, nothing changes.
        assert!(!st.reconcile(&v("0.1.0"), 1000 + 60, tmp.path()));
        assert_eq!(st.deferred_until(&v("0.2.0"), 1060), Some(1000 + 600));
        // Grace elapsed, still old: failed, backed off 24 h.
        assert!(st.reconcile(&v("0.1.0"), 1000 + 601, tmp.path()));
        assert_eq!(st.failed, Some(attempt));
        assert_eq!(st.deferred_until(&v("0.2.0"), 2000), Some(1000 + 24 * 3600));
        assert_eq!(st.deferred_until(&v("0.2.0"), 1000 + 24 * 3600), None);
        assert_eq!(st.deferred_until(&v("0.3.0"), 2000), None);
        // Applied later: everything cleared.
        assert!(st.reconcile(&v("0.2.0"), 5000, tmp.path()));
        assert_eq!(st, UpdateState::default());
    }

    #[test]
    fn save_and_load_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let st = UpdateState {
            failed: Some(Stamp {
                version: "1.0.0".into(),
                at: 5,
            }),
            ..Default::default()
        };
        st.save(tmp.path()).unwrap();
        assert_eq!(UpdateState::load(tmp.path()), st);
    }
}
