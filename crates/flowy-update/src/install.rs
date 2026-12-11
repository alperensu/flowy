//! Launching a verified installer.

use std::fs::{self, File};
use std::path::{Path, PathBuf};

use semver::Version;

use crate::error::Result;
#[cfg(windows)]
use crate::error::UpdateError;

/// Sub-directory of the app data dir that holds per-run download dirs.
pub(crate) const UPDATES_DIR: &str = "updates";

/// cargo-packager NSIS template: passive mode (progress bar, no questions).
pub const NSIS_PASSIVE_ARG: &str = "/P";
/// NSIS standard silent mode (no UI at all).
pub const NSIS_SILENT_ARG: &str = "/S";
/// cargo-packager NSIS template: relaunch the app after installing.
pub const NSIS_RESTART_ARG: &str = "/R";

/// Installer UI level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallerUi {
    /// Progress window, no interaction (`/P`). Use for "install now".
    Passive,
    /// No window (`/S`). Use for install-on-exit.
    Silent,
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
/// deletion until it is launched or dropped. Keep it alive for
/// install-on-exit; dropping it without launching leaves the file to be
/// removed by [`cleanup_stale_downloads`].
#[derive(Debug)]
pub struct VerifiedInstaller {
    path: PathBuf,
    run_dir: PathBuf,
    version: Version,
    lock: File,
}

impl VerifiedInstaller {
    pub(crate) fn new(path: PathBuf, run_dir: PathBuf, version: Version, lock: File) -> Self {
        Self {
            path,
            run_dir,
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

    /// Starts the installer by its full path while the verification lock is
    /// still held. On `Ok` the caller must exit the app promptly so the
    /// installer can replace its files. Falls back to an elevation prompt
    /// (ShellExecuteEx "runas") if the installer requires administrator rights.
    ///
    /// For "install on next exit" keep this value until shutdown and call
    /// `launch(InstallerUi::Silent, false)` as the last step before exiting.
    pub fn launch(self, ui: InstallerUi, restart_app: bool) -> Result<()> {
        let args = installer_args(ui, restart_app);
        let result = spawn(&self.path, &self.run_dir, &args);
        // The lock is released only now, after the process exists.
        drop(self.lock);
        result
    }

    /// Deletes the installer without running it.
    pub fn discard(self) {
        drop(self.lock);
        let _ = fs::remove_dir_all(&self.run_dir);
    }
}

/// Removes leftover download directories under `data_dir/updates`. Call it
/// once at startup; directories still in use are skipped.
pub fn cleanup_stale_downloads(data_dir: &Path) {
    crate::verify::cleanup_runs(&data_dir.join(UPDATES_DIR));
}

#[cfg(windows)]
pub(crate) fn spawn(path: &Path, dir: &Path, args: &[&str]) -> Result<()> {
    use std::process::Command;
    const ERROR_ELEVATION_REQUIRED: i32 = 740;

    match Command::new(path).args(args).current_dir(dir).spawn() {
        Ok(_child) => Ok(()),
        Err(e) if e.raw_os_error() == Some(ERROR_ELEVATION_REQUIRED) => {
            shell_execute_runas(path, dir, &args.join(" "))
        }
        Err(e) => Err(UpdateError::Launch(e.to_string())),
    }
}

#[cfg(windows)]
fn shell_execute_runas(path: &Path, dir: &Path, params: &str) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::{SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }
    let verb = wide("runas".as_ref());
    let file = wide(path.as_os_str());
    let params = wide(params.as_ref());
    let directory = wide(dir.as_os_str());
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC,
        lpVerb: verb.as_ptr(),
        lpFile: file.as_ptr(),
        lpParameters: params.as_ptr(),
        lpDirectory: directory.as_ptr(),
        nShow: SW_SHOWNORMAL,
        ..Default::default()
    };
    // SAFETY: every pointer refers to a NUL-terminated buffer that outlives
    // the call; SEE_MASK_NOASYNC makes the call complete synchronously.
    let ok = unsafe { ShellExecuteExW(&mut info) };
    if ok == 0 {
        return Err(UpdateError::Launch(
            std::io::Error::last_os_error().to_string(),
        ));
    }
    Ok(())
}

#[cfg(not(windows))]
pub(crate) fn spawn(_path: &Path, _dir: &Path, _args: &[&str]) -> Result<()> {
    Err(crate::error::UpdateError::Unsupported)
}
