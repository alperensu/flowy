//! User-facing update preferences. Persistence is the caller's job; this
//! module only defines the setting keys, defaults and the scheduling rule.

use std::time::Duration;

/// Setting key: `true`/`false`, check GitHub for new releases automatically.
pub const SETTING_AUTO_CHECK: &str = "update.auto_check";
/// Setting key: `true`/`false`, download (and verify) a found update automatically.
pub const SETTING_AUTO_DOWNLOAD: &str = "update.auto_download";
/// Setting key: install mode, `"ask"` or `"on_exit"` (see [`InstallMode`]).
pub const SETTING_AUTO_INSTALL: &str = "update.auto_install";
/// Setting key: unix seconds of the last completed check.
pub const SETTING_LAST_CHECK: &str = "update.last_check";
/// Setting key: number of consecutive failed checks (drives the backoff).
pub const SETTING_CHECK_FAILURES: &str = "update.check_failures";
/// Setting key: JSON from [`crate::Updater::cache_snapshot`] (ETag + last release).
pub const SETTING_CACHE: &str = "update.cache";

/// Minimum spacing between periodic checks (GitHub allows 60 unauthenticated
/// API calls per hour per IP; we use at most a handful per day).
pub const CHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
/// A startup check is skipped if the previous one is more recent than this,
/// so restarting the app repeatedly cannot burn the rate limit.
pub const STARTUP_MIN_GAP: Duration = Duration::from_secs(10 * 60);
/// First retry delay after a failed check (offline, rate limited, …); it
/// doubles per consecutive failure up to [`CHECK_INTERVAL`].
pub const FAILURE_BACKOFF: Duration = Duration::from_secs(15 * 60);

/// What to do with a downloaded, verified installer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InstallMode {
    /// Show a prompt; install (and restart) only when the user agrees.
    #[default]
    Ask,
    /// Install silently when the user quits the app.
    OnExit,
}

impl InstallMode {
    /// Value stored under [`SETTING_AUTO_INSTALL`].
    pub fn as_setting(self) -> &'static str {
        match self {
            InstallMode::Ask => "ask",
            InstallMode::OnExit => "on_exit",
        }
    }

    /// Parses a stored value; unknown values fall back to [`InstallMode::Ask`].
    pub fn from_setting(value: &str) -> Self {
        match value.trim() {
            "on_exit" => InstallMode::OnExit,
            _ => InstallMode::Ask,
        }
    }
}

/// Update preferences plus the persisted last-check time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdatePolicy {
    /// [`SETTING_AUTO_CHECK`], default `true`.
    pub auto_check: bool,
    /// [`SETTING_AUTO_DOWNLOAD`], default `true`.
    pub auto_download: bool,
    /// [`SETTING_AUTO_INSTALL`], default [`InstallMode::Ask`].
    pub install_mode: InstallMode,
    /// [`SETTING_LAST_CHECK`]: unix seconds of the last check attempt
    /// (successful or not), if any.
    pub last_check_unix: Option<u64>,
    /// [`SETTING_CHECK_FAILURES`]: consecutive failed checks.
    pub failed_checks: u32,
}

impl Default for UpdatePolicy {
    fn default() -> Self {
        Self {
            auto_check: true,
            auto_download: true,
            install_mode: InstallMode::Ask,
            last_check_unix: None,
            failed_checks: 0,
        }
    }
}

impl UpdatePolicy {
    /// Whether an automatic check should run now.
    ///
    /// `at_startup` relaxes the interval to [`STARTUP_MIN_GAP`]; otherwise
    /// [`CHECK_INTERVAL`] applies. A clock that went backwards counts as due.
    pub fn should_check(&self, now_unix: u64, at_startup: bool) -> bool {
        if !self.auto_check {
            return false;
        }
        let Some(last) = self.last_check_unix else {
            return true;
        };
        if now_unix < last {
            return true;
        }
        let gap = if self.failed_checks > 0 {
            let factor = 1u64 << (self.failed_checks - 1).min(10);
            FAILURE_BACKOFF
                .as_secs()
                .saturating_mul(factor)
                .min(CHECK_INTERVAL.as_secs())
        } else if at_startup {
            STARTUP_MIN_GAP.as_secs()
        } else {
            CHECK_INTERVAL.as_secs()
        };
        now_unix - last >= gap
    }

    /// Records a finished check attempt. Call it after every check, also on
    /// failure (offline, rate limit), then persist `last_check_unix` and
    /// `failed_checks`; failures back off from [`FAILURE_BACKOFF`].
    pub fn record_check(&mut self, now_unix: u64, succeeded: bool) {
        self.last_check_unix = Some(now_unix);
        self.failed_checks = if succeeded {
            0
        } else {
            self.failed_checks.saturating_add(1)
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_spec() {
        let p = UpdatePolicy::default();
        assert!(p.auto_check && p.auto_download);
        assert_eq!(p.install_mode, InstallMode::Ask);
    }

    #[test]
    fn schedule() {
        let mut p = UpdatePolicy::default();
        assert!(p.should_check(1000, false));
        p.last_check_unix = Some(1000);
        assert!(!p.should_check(1000 + 60, true));
        assert!(p.should_check(1000 + 601, true));
        assert!(!p.should_check(1000 + 601, false));
        assert!(p.should_check(1000 + 6 * 3600, false));
        assert!(p.should_check(10, false));
        p.auto_check = false;
        assert!(!p.should_check(u64::MAX, true));
    }

    #[test]
    fn failures_back_off() {
        let mut p = UpdatePolicy::default();
        p.record_check(1000, false);
        assert!(!p.should_check(1000 + 14 * 60, true));
        assert!(p.should_check(1000 + 15 * 60, false));
        p.record_check(2000, false);
        assert!(!p.should_check(2000 + 29 * 60, false));
        assert!(p.should_check(2000 + 30 * 60, false));
        for _ in 0..20 {
            p.record_check(3000, false);
        }
        assert!(p.should_check(3000 + 6 * 3600, false));
        p.record_check(4000, true);
        assert_eq!(p.failed_checks, 0);
        assert!(!p.should_check(4000 + 3600, false));
    }

    #[test]
    fn install_mode_roundtrip() {
        for m in [InstallMode::Ask, InstallMode::OnExit] {
            assert_eq!(InstallMode::from_setting(m.as_setting()), m);
        }
        assert_eq!(InstallMode::from_setting("bogus"), InstallMode::Ask);
    }
}
