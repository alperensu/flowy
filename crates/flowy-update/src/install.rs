//! Installing a verified update through the `--apply-update` helper.
//!
//! The running app never starts the installer itself, because the installer
//! has to replace the app's files and cannot do so while the app is still
//! shutting down. Instead [`VerifiedInstaller::launch_after_exit`] starts a
//! second copy of the app exe with
//! `--apply-update <installer> --wait-pid <app pid> --installer-ui <ui> [--restart]`
//! and the app exits. That copy runs [`apply_pending_update_and_exit`] at the
//! very top of `main`, before any UI or single-instance logic:
//!
//! 1. It treats its arguments as hostile. The installer must sit in
//!    `data_dir/updates/run-*`, carry a stable version newer than its own, and
//!    verify against the embedded keys with the `file:` binding.
//! 2. It locks the file first, so there is no unlocked gap when the app's own
//!    lock goes away, then waits up to [`EXIT_DEADLINE`] for the app to exit.
//!    On timeout it gives up without launching anything.
//! 3. It verifies through its own lock, starts the installer by full path (no
//!    shell) and exits immediately so the installer can replace this exe.

use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::Duration;

use semver::Version;

use crate::error::{Result, UpdateError, short};
use crate::state::{Stamp, UpdateState, now_unix};
use crate::verify::{open_locked, verify_on_disk};

/// Sub-directory of the app data dir that holds per-run download dirs.
pub(crate) const UPDATES_DIR: &str = "updates";

/// cargo-packager NSIS template: passive mode (progress bar, no questions).
pub const NSIS_PASSIVE_ARG: &str = "/P";
/// NSIS standard silent mode (no UI at all).
pub const NSIS_SILENT_ARG: &str = "/S";
/// cargo-packager NSIS template: relaunch the app after installing.
pub const NSIS_RESTART_ARG: &str = "/R";

/// Helper flag: path of the verified installer.
pub const APPLY_UPDATE_ARG: &str = "--apply-update";
/// Helper flag: PID of the app instance that must exit first.
pub const WAIT_PID_ARG: &str = "--wait-pid";
/// Helper flag: `passive` or `silent`.
pub const INSTALLER_UI_ARG: &str = "--installer-ui";
/// Helper flag: relaunch Flowy after installing.
pub const RESTART_ARG: &str = "--restart";

/// After [`VerifiedInstaller::launch_after_exit`] succeeds, the app must exit
/// within this time, or the helper gives up and nothing is installed.
pub const EXIT_DEADLINE: Duration = Duration::from_secs(30);

/// Installer UI level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallerUi {
    /// Progress window, no interaction (`/P`). Use for "install now".
    Passive,
    /// No window (`/S`). Use for install-on-exit.
    Silent,
}

impl InstallerUi {
    fn as_arg(self) -> &'static str {
        match self {
            InstallerUi::Passive => "passive",
            InstallerUi::Silent => "silent",
        }
    }

    fn from_arg(s: &OsStr) -> Option<Self> {
        match s.to_str()? {
            "passive" => Some(InstallerUi::Passive),
            "silent" => Some(InstallerUi::Silent),
            _ => None,
        }
    }
}

/// Command-line arguments for the NSIS installer.
pub fn installer_args(ui: InstallerUi, restart_app: bool) -> Vec<&'static str> {
    let mut args = vec![match ui {
        InstallerUi::Passive => NSIS_PASSIVE_ARG,
        InstallerUi::Silent => NSIS_SILENT_ARG,
    }];
    if restart_app {
        args.push(NSIS_RESTART_ARG);
    }
    args
}

/// A downloaded installer whose signature (and SHA-256, when published) was
/// verified. The file stays open with a share mode that denies writes and
/// deletion. It is also recorded as the pending install, so after a crash or
/// restart [`crate::Updater::resume_pending`] re-verifies and returns it.
#[derive(Debug)]
pub struct VerifiedInstaller {
    path: PathBuf,
    run_dir: PathBuf,
    updates_dir: PathBuf,
    version: Version,
    lock: File,
}

/// Returned when the helper could not be started; the installer is handed
/// back unchanged so the caller can retry or keep it for later.
#[derive(Debug)]
pub struct LaunchError {
    /// Why the launch failed.
    pub error: UpdateError,
    /// The untouched, still locked installer.
    pub installer: VerifiedInstaller,
}

/// The helper is running and waits for this process to exit. The caller
/// **must** exit within [`EXIT_DEADLINE`] (call [`LaunchedInstaller::exit_now`]
/// or finish a quick graceful shutdown). Keep this value alive until exit: it
/// holds the verification lock.
#[must_use = "the app must exit within EXIT_DEADLINE for the update to install"]
#[derive(Debug)]
pub struct LaunchedInstaller {
    version: Version,
    _lock: File,
}

impl LaunchedInstaller {
    /// Version being installed.
    pub fn version(&self) -> &Version {
        &self.version
    }

    /// Exits the process right away (exit code 0).
    pub fn exit_now(self) -> ! {
        std::process::exit(0)
    }
}

impl VerifiedInstaller {
    pub(crate) fn new(
        path: PathBuf,
        run_dir: PathBuf,
        updates_dir: PathBuf,
        version: Version,
        lock: File,
    ) -> Self {
        Self {
            path,
            run_dir,
            updates_dir,
            version,
            lock,
        }
    }

    /// Version this installer installs.
    pub fn version(&self) -> &Version {
        &self.version
    }

    /// Full path of the verified installer.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Starts the `--apply-update` helper (this app's own exe) and records the
    /// attempt. On `Ok` the app must exit within [`EXIT_DEADLINE`]. On `Err`
    /// nothing was started and the installer is returned in the error.
    ///
    /// "Install now": `launch_after_exit(InstallerUi::Passive, true)`, then exit.
    /// "Install on exit": keep the `VerifiedInstaller` until shutdown, then
    /// `launch_after_exit(InstallerUi::Silent, false)` as the last step.
    pub fn launch_after_exit(
        self,
        ui: InstallerUi,
        restart_app: bool,
    ) -> std::result::Result<LaunchedInstaller, Box<LaunchError>> {
        match std::env::current_exe() {
            Ok(exe) => self.launch_with_helper(&exe, ui, restart_app),
            Err(e) => Err(Box::new(LaunchError {
                error: UpdateError::Launch(short(e.to_string())),
                installer: self,
            })),
        }
    }

    pub(crate) fn launch_with_helper(
        self,
        helper_exe: &Path,
        ui: InstallerUi,
        restart_app: bool,
    ) -> std::result::Result<LaunchedInstaller, Box<LaunchError>> {
        let args = helper_args(&self.path, std::process::id(), ui, restart_app);
        if let Err(error) = spawn_helper(helper_exe, &args) {
            return Err(Box::new(LaunchError {
                error,
                installer: self,
            }));
        }
        let mut state = UpdateState::load(&self.updates_dir);
        state.attempt = Some(Stamp {
            version: self.version.to_string(),
            at: now_unix(),
        });
        let _ = state.save(&self.updates_dir);
        Ok(LaunchedInstaller {
            version: self.version,
            _lock: self.lock,
        })
    }

    /// Deletes the installer without running it and forgets it as pending.
    pub fn discard(self) {
        drop(self.lock);
        let mut state = UpdateState::load(&self.updates_dir);
        if state
            .pending
            .as_ref()
            .and_then(|p| p.path(&self.updates_dir))
            .is_some_and(|p| p == self.path)
        {
            state.pending = None;
            let _ = state.save(&self.updates_dir);
        }
        let _ = fs::remove_dir_all(&self.run_dir);
    }
}

pub(crate) fn helper_args(
    installer: &Path,
    pid: u32,
    ui: InstallerUi,
    restart_app: bool,
) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec![
        APPLY_UPDATE_ARG.into(),
        installer.as_os_str().to_owned(),
        WAIT_PID_ARG.into(),
        pid.to_string().into(),
        INSTALLER_UI_ARG.into(),
        ui.as_arg().into(),
    ];
    if restart_app {
        args.push(RESTART_ARG.into());
    }
    args
}

/// Parsed `--apply-update` invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ApplyRequest {
    pub installer: PathBuf,
    pub wait_pid: u32,
    pub ui: InstallerUi,
    pub restart: bool,
}

/// `None` = not a helper invocation; `Some(Err)` = malformed helper args.
pub(crate) fn parse_apply_args(args: &[OsString]) -> Option<std::result::Result<ApplyRequest, ()>> {
    args.iter().position(|a| a == APPLY_UPDATE_ARG)?;
    let value = |flag: &str| {
        args.iter()
            .position(|a| a == flag)
            .and_then(|i| args.get(i + 1))
    };
    let parsed = (|| {
        Some(ApplyRequest {
            installer: PathBuf::from(value(APPLY_UPDATE_ARG)?),
            wait_pid: value(WAIT_PID_ARG)?.to_str()?.parse().ok()?,
            ui: InstallerUi::from_arg(value(INSTALLER_UI_ARG)?)?,
            restart: args.iter().any(|a| a == RESTART_ARG),
        })
    })();
    Some(parsed.ok_or(()))
}

/// Call first thing in `main`, before any UI. If the process was started as
/// the update helper (`--apply-update …`) this applies the update and exits
/// the process; otherwise it returns immediately and startup continues.
///
/// `current_version` is `env!("CARGO_PKG_VERSION")`, `data_dir` the same app
/// data directory given to [`crate::Updater::new`].
pub fn apply_pending_update_and_exit(
    args: impl IntoIterator<Item = OsString>,
    current_version: &str,
    data_dir: &Path,
) {
    let args: Vec<OsString> = args.into_iter().collect();
    let Some(request) = parse_apply_args(&args) else {
        return;
    };
    let code = match request {
        Ok(req) => {
            match run_apply(
                &req,
                current_version,
                data_dir,
                crate::keys::EMBEDDED_PUBLIC_KEYS,
                wait_for_pid,
                spawn_installer,
            ) {
                Ok(()) => 0,
                Err(_) => 1,
            }
        }
        Err(()) => 2,
    };
    std::process::exit(code)
}

/// Helper core, with process waiting/spawning injected for tests.
pub(crate) fn run_apply<S: AsRef<str>>(
    req: &ApplyRequest,
    current_version: &str,
    data_dir: &Path,
    keys: &[S],
    wait: impl FnOnce(u32, Duration) -> bool,
    spawn: impl FnOnce(&Path, &Path, &[&str]) -> Result<()>,
) -> Result<()> {
    let current = Version::parse(current_version.trim())
        .map_err(|_| UpdateError::InvalidMetadata("geçersiz uygulama sürümü".to_owned()))?;
    // The installer must live in data_dir/updates/run-*/.
    let updates =
        fs::canonicalize(data_dir.join(UPDATES_DIR)).map_err(|_| UpdateError::InvalidDataDir)?;
    let path = fs::canonicalize(&req.installer).map_err(|_| UpdateError::InvalidDataDir)?;
    let run_dir = path.parent().ok_or(UpdateError::InvalidDataDir)?;
    let in_run_dir = run_dir.parent() == Some(updates.as_path())
        && run_dir
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("run-"));
    if !in_run_dir {
        return Err(UpdateError::InvalidDataDir);
    }
    // Lock before the app's lock disappears, then wait for the app to exit.
    let lock = open_locked(&path)?;
    if !wait(req.wait_pid, EXIT_DEADLINE) {
        return Err(UpdateError::Launch(
            "uygulama zamanında kapanmadı".to_owned(),
        ));
    }
    let (version, _sha) = verify_on_disk(&lock, &path, keys)?;
    if version <= current {
        return Err(UpdateError::InvalidMetadata(
            "kurulum dosyası daha yeni bir sürüm değil".to_owned(),
        ));
    }
    let args = installer_args(req.ui, req.restart);
    let result = spawn(&path, run_dir, &args);
    drop(lock);
    result
}

/// Removes leftover download directories under `data_dir/updates`, keeping
/// the pending install. Call it at startup after
/// [`crate::Updater::resume_pending`].
pub fn cleanup_stale_downloads(data_dir: &Path) {
    let updates = data_dir.join(UPDATES_DIR);
    let state = UpdateState::load(&updates);
    crate::verify::cleanup_runs(&updates, state.keep_dir());
}

/// Starts the installer by full path, no shell. Flowy installs per-user
/// (cargo-packager NSIS `installMode = currentUser`), so an installer that
/// demands elevation (`ERROR_ELEVATION_REQUIRED`) is refused instead of
/// elevated: a UAC-elevated stub in a user-writable directory would be a DLL
/// planting target.
#[cfg(windows)]
pub(crate) fn spawn_installer(path: &Path, dir: &Path, args: &[&str]) -> Result<()> {
    use std::process::Command;
    const ERROR_ELEVATION_REQUIRED: i32 = 740;

    match Command::new(path).args(args).current_dir(dir).spawn() {
        Ok(_child) => Ok(()),
        Err(e) if e.raw_os_error() == Some(ERROR_ELEVATION_REQUIRED) => {
            Err(UpdateError::ElevationRequired)
        }
        Err(e) => Err(UpdateError::Launch(short(e.to_string()))),
    }
}

#[cfg(not(windows))]
pub(crate) fn spawn_installer(_path: &Path, _dir: &Path, _args: &[&str]) -> Result<()> {
    Err(UpdateError::Unsupported)
}

/// Starts the helper detached from this process (and, if allowed, outside any
/// job object that would kill it together with the app).
#[cfg(windows)]
fn spawn_helper(exe: &Path, args: &[OsString]) -> Result<()> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    use windows_sys::Win32::System::Threading::{
        CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS,
    };

    let base = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP;
    let start = |flags: u32| {
        Command::new(exe)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(flags)
            .spawn()
    };
    start(base | CREATE_BREAKAWAY_FROM_JOB)
        .or_else(|_| start(base))
        .map(|_| ())
        .map_err(|e| UpdateError::Launch(short(e.to_string())))
}

#[cfg(not(windows))]
fn spawn_helper(_exe: &Path, _args: &[OsString]) -> Result<()> {
    Err(UpdateError::Unsupported)
}

/// Waits until process `pid` has exited (or is already gone).
#[cfg(windows)]
pub(crate) fn wait_for_pid(pid: u32, limit: Duration) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };
    // SAFETY: plain Win32 calls; the handle is closed before returning.
    unsafe {
        let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if handle.is_null() {
            return true;
        }
        let ms = u32::try_from(limit.as_millis()).unwrap_or(u32::MAX);
        let r = WaitForSingleObject(handle, ms);
        CloseHandle(handle);
        r == WAIT_OBJECT_0
    }
}

#[cfg(not(windows))]
pub(crate) fn wait_for_pid(_pid: u32, _limit: Duration) -> bool {
    false
}

/// Rejects data directories outside `%LOCALAPPDATA%` (Windows).
#[cfg(windows)]
pub(crate) fn check_data_dir(data_dir: &Path) -> Result<()> {
    let local = std::env::var_os("LOCALAPPDATA").ok_or(UpdateError::InvalidDataDir)?;
    fs::create_dir_all(data_dir)?;
    let local = fs::canonicalize(local).map_err(|_| UpdateError::InvalidDataDir)?;
    let dir = fs::canonicalize(data_dir).map_err(|_| UpdateError::InvalidDataDir)?;
    if dir.starts_with(&local) && dir != local {
        Ok(())
    } else {
        Err(UpdateError::InvalidDataDir)
    }
}

#[cfg(not(windows))]
pub(crate) fn check_data_dir(data_dir: &Path) -> Result<()> {
    fs::create_dir_all(data_dir)?;
    Ok(())
}
