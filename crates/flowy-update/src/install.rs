//! Installing a verified update through the update helper.
//!
//! The running app never starts the installer itself: the installer has to
//! replace the app's files and cannot while the app is shutting down, and
//! NSIS's "app is running" check would also see a helper that runs under the
//! app's own exe name. So [`VerifiedInstaller::launch_after_exit`] copies the
//! app exe into the per-run dir as [`HELPER_EXE_NAME`] (size + SHA-256 checked
//! after the copy, then locked) and starts that copy with
//! `--apply-update <installer> --wait-pid <app pid> --installer-ui <ui> [--restart]`.
//! The app then exits. The copy runs [`apply_pending_update_and_exit`] at the
//! very top of `main`, before any UI or single-instance logic:
//!
//! 1. It treats its arguments as hostile. The installer must sit in
//!    `data_dir/updates/run-*`, carry a stable version newer than its own, and
//!    verify against the embedded keys with the `file:` binding.
//! 2. It locks the file first, so there is no unlocked gap when the app's own
//!    lock goes away, then waits up to [`EXIT_DEADLINE`] for the app to exit.
//! 3. It verifies through its own lock and starts the installer by full path
//!    (no shell). Only then is the attempt recorded in `state.json`. It waits
//!    up to [`INSTALLER_WAIT_LIMIT`] for the installer and reads its exit code.
//! 4. On failure it classifies the outcome in `state.json`:
//!    - transient (app slow to exit, installer non-zero exit such as "app is
//!      running"): kept and retried at the next start, up to
//!      [`crate::MAX_TRANSIENT_RETRIES`] times;
//!    - permanent (bad signature, elevation required, version not newer):
//!      installer deleted, version backed off for [`crate::FAILED_INSTALL_BACKOFF`].
//!
//!    If the installer is still running at [`INSTALLER_WAIT_LIMIT`] the helper
//!    exits quietly: no retry is counted and the app is not reopened. The
//!    recorded attempt stays "in progress" and the next start reconciles it by
//!    version (see [`crate::INSTALL_GRACE`]).
//! 5. The app is reopened by the helper itself, never by NSIS `/R`. With
//!    `--restart` (install now): after a successful install, or after a
//!    failure once the app had exited. Without it (install on exit) the user
//!    chose to quit, so the app is not reopened. The exe to reopen is
//!    `state.app_exe`, trusted only if its bytes equal the helper's own exe
//!    (the hash-checked copy of it) before the installer runs; after an
//!    install its file version, when readable, must be at least the installed
//!    version.

use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use semver::Version;
use sha2::{Digest, Sha256};

use crate::error::{Result, UpdateError, short};
use crate::release::version_from_installer_name;
use crate::state::{FailureKind, Stamp, UpdateState, now_unix};
use crate::verify::{open_locked, verify_on_disk};

/// Sub-directory of the app data dir that holds per-run download dirs.
pub(crate) const UPDATES_DIR: &str = "updates";

/// File name of the helper copy inside the per-run dir.
pub const HELPER_EXE_NAME: &str = "flowy-guncelleyici.exe";

/// App-local runtime DLLs shipped next to `Flowy.exe` (Skia needs the MSVC
/// runtime). Copied next to the helper when present, so the helper starts on
/// machines without the VC++ redistributable. Nothing else is ever copied.
pub const HELPER_RUNTIME_DLLS: &[&str] =
    &["msvcp140.dll", "vcruntime140.dll", "vcruntime140_1.dll"];

/// cargo-packager NSIS template: passive mode (progress bar, no questions).
pub const NSIS_PASSIVE_ARG: &str = "/P";
/// NSIS standard silent mode (no UI at all).
pub const NSIS_SILENT_ARG: &str = "/S";

/// Helper flag: path of the verified installer.
pub const APPLY_UPDATE_ARG: &str = "--apply-update";
/// Helper flag: PID of the app instance that must exit first.
pub const WAIT_PID_ARG: &str = "--wait-pid";
/// Helper flag: `passive` or `silent`.
pub const INSTALLER_UI_ARG: &str = "--installer-ui";
/// Helper flag: relaunch Flowy after installing.
pub const RESTART_ARG: &str = "--restart";

/// After [`VerifiedInstaller::launch_after_exit`] succeeds, the app must exit
/// within this time, or the helper gives up (transient failure).
pub const EXIT_DEADLINE: Duration = Duration::from_secs(30);
/// How long the helper waits for the installer to finish.
pub const INSTALLER_WAIT_LIMIT: Duration = Duration::from_secs(10 * 60);

// A helper that gives up waiting leaves the attempt "in progress"; the next
// start must not call it failed while the installer may still be running.
const _: () = assert!(crate::state::INSTALL_GRACE.as_secs() > 2 * INSTALLER_WAIT_LIMIT.as_secs());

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

/// Command-line arguments for the NSIS installer. There is deliberately no
/// `/R`: the helper reopens the app itself after checking the result.
pub fn installer_args(ui: InstallerUi) -> Vec<&'static str> {
    vec![match ui {
        InstallerUi::Passive => NSIS_PASSIVE_ARG,
        InstallerUi::Silent => NSIS_SILENT_ARG,
    }]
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
/// holds the verification locks.
#[must_use = "the app must exit within EXIT_DEADLINE for the update to install"]
#[derive(Debug)]
pub struct LaunchedInstaller {
    version: Version,
    _lock: File,
    /// Locks on the helper exe and its runtime DLL copies.
    _helper_locks: Vec<File>,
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

/// Copies a regular file `src` to a new `dst`, then locks `dst` and checks
/// that its size and SHA-256 equal the source's.
fn copy_verified(src: &Path, dst: &Path) -> Result<File> {
    let failed = || UpdateError::Launch("güncelleyici kopyalanamadı".to_owned());
    // Leftover from an earlier (transient) attempt.
    let _ = fs::remove_file(dst);
    if !fs::symlink_metadata(src).is_ok_and(|m| m.is_file()) {
        return Err(failed());
    }
    {
        let mut from = File::open(src).map_err(|_| failed())?;
        let mut out = OpenOptions::new().write(true).create_new(true).open(dst)?;
        std::io::copy(&mut from, &mut out)?;
        out.sync_all()?;
    }
    let lock = open_locked(dst)?;
    let copied = digest(&lock)?;
    let original = digest(File::open(src)?)?;
    if copied != original {
        return Err(failed());
    }
    Ok(lock)
}

/// Removes the destination of each staged copy.
fn remove_copies(copies: &[(PathBuf, PathBuf)]) {
    for (_, dst) in copies {
        let _ = fs::remove_file(dst);
    }
}

/// Size and SHA-256 of everything readable from `r`.
fn digest(mut r: impl Read) -> std::io::Result<(u64, [u8; 32])> {
    let mut sha = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = r.read(&mut buf)?;
        if n == 0 {
            return Ok((total, sha.finalize().into()));
        }
        total += n as u64;
        sha.update(&buf[..n]);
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

    /// Copies this app's exe next to the installer as [`HELPER_EXE_NAME`] and
    /// starts it as the update helper. On `Ok` the app must exit within
    /// [`EXIT_DEADLINE`]. On `Err` nothing was started and the installer is
    /// returned in the error. A portable copy ([`crate::InstallKind`]) gets
    /// [`UpdateError::PortableUnsupported`].
    ///
    /// "Install now": `launch_after_exit(InstallerUi::Passive, true)`, then exit.
    /// "Install on exit": keep the `VerifiedInstaller` until shutdown, then
    /// `launch_after_exit(InstallerUi::Silent, false)` as the last step.
    pub fn launch_after_exit(
        self,
        ui: InstallerUi,
        restart_app: bool,
    ) -> std::result::Result<LaunchedInstaller, Box<LaunchError>> {
        if crate::portable::InstallKind::detect() == crate::portable::InstallKind::Portable {
            return Err(Box::new(LaunchError {
                error: UpdateError::PortableUnsupported,
                installer: self,
            }));
        }
        match std::env::current_exe() {
            Ok(exe) => self.launch_with_helper(&exe, ui, restart_app, spawn_helper),
            Err(e) => Err(Box::new(LaunchError {
                error: UpdateError::Launch(short(e.to_string())),
                installer: self,
            })),
        }
    }

    /// Copies `source_exe` into the run dir as [`HELPER_EXE_NAME`], plus each
    /// [`HELPER_RUNTIME_DLLS`] entry present next to it. Every copy is
    /// size + SHA-256 checked and locked. On error all copies are removed.
    fn stage_helper(&self, source_exe: &Path) -> Result<(PathBuf, Vec<File>)> {
        let dest = self.run_dir.join(HELPER_EXE_NAME);
        let mut copies = vec![(source_exe.to_path_buf(), dest.clone())];
        if let Some(app_dir) = source_exe.parent() {
            for name in HELPER_RUNTIME_DLLS {
                let src = app_dir.join(name);
                if fs::symlink_metadata(&src).is_ok() {
                    copies.push((src, self.run_dir.join(name)));
                }
            }
        }
        let mut locks = Vec::with_capacity(copies.len());
        for (src, dst) in &copies {
            match copy_verified(src, dst) {
                Ok(lock) => locks.push(lock),
                Err(e) => {
                    drop(locks);
                    remove_copies(&copies);
                    return Err(e);
                }
            }
        }
        Ok((dest, locks))
    }

    pub(crate) fn launch_with_helper(
        self,
        source_exe: &Path,
        ui: InstallerUi,
        restart_app: bool,
        spawn: impl FnOnce(&Path, &[OsString]) -> Result<()>,
    ) -> std::result::Result<LaunchedInstaller, Box<LaunchError>> {
        let (helper, helper_locks) = match self.stage_helper(source_exe) {
            Ok(staged) => staged,
            Err(error) => {
                return Err(Box::new(LaunchError {
                    error,
                    installer: self,
                }));
            }
        };
        let mut state = UpdateState::load(&self.updates_dir);
        state.app_exe = source_exe.to_str().map(str::to_owned);
        let _ = state.save(&self.updates_dir);
        let args = helper_args(&self.path, std::process::id(), ui, restart_app);
        if let Err(error) = spawn(&helper, &args) {
            drop(helper_locks);
            let _ = fs::remove_file(&helper);
            for name in HELPER_RUNTIME_DLLS {
                let _ = fs::remove_file(self.run_dir.join(name));
            }
            return Err(Box::new(LaunchError {
                error,
                installer: self,
            }));
        }
        Ok(LaunchedInstaller {
            version: self.version,
            _lock: self.lock,
            _helper_locks: helper_locks,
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

/// Process operations of the helper; injected in tests.
pub(crate) trait ProcessOps {
    /// `true` once `pid` has exited (or was already gone) within `limit`.
    fn wait_for_exit(&mut self, pid: u32, limit: Duration) -> bool;
    /// Starts the installer (does not wait).
    fn start_installer(&mut self, path: &Path, dir: &Path, args: &[&str]) -> Result<()>;
    /// Exit code of the started installer, `None` if still running at `limit`.
    fn wait_installer(&mut self, limit: Duration) -> Option<i32>;
    /// Starts the installed app again.
    fn relaunch_app(&mut self, exe: &Path);
    /// Path of the running helper (the hash-checked copy of the app exe).
    fn helper_exe(&self) -> Option<PathBuf>;
    /// File version (major.minor.patch) of `exe`, `None` if not readable.
    fn file_version(&self, exe: &Path) -> Option<Version>;
}

#[derive(Default)]
struct RealOps {
    child: Option<std::process::Child>,
}

impl ProcessOps for RealOps {
    fn wait_for_exit(&mut self, pid: u32, limit: Duration) -> bool {
        wait_for_pid(pid, limit)
    }

    fn start_installer(&mut self, path: &Path, dir: &Path, args: &[&str]) -> Result<()> {
        self.child = Some(spawn_installer(path, dir, args)?);
        Ok(())
    }

    fn wait_installer(&mut self, limit: Duration) -> Option<i32> {
        let child = self.child.as_mut()?;
        let deadline = Instant::now() + limit;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return Some(status.code().unwrap_or(-1)),
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(250));
                }
                Ok(None) | Err(_) => return None,
            }
        }
    }

    fn relaunch_app(&mut self, exe: &Path) {
        let _ = spawn_helper(exe, &[]);
    }

    fn helper_exe(&self) -> Option<PathBuf> {
        std::env::current_exe().ok()
    }

    fn file_version(&self, exe: &Path) -> Option<Version> {
        file_version(exe)
    }
}

/// Reads the fixed file version of a PE file. `None` when it has no version
/// resource or the version is 0.0.0.
#[cfg(windows)]
pub(crate) fn file_version(exe: &Path) -> Option<Version> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileVersionInfoSizeW, GetFileVersionInfoW, VS_FIXEDFILEINFO, VerQueryValueW,
    };
    const MAX_VERSION_INFO: u32 = 1024 * 1024;
    let wide: Vec<u16> = exe.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut handle = 0u32;
    // SAFETY: `wide` is NUL-terminated and outlives the call.
    let size = unsafe { GetFileVersionInfoSizeW(wide.as_ptr(), &mut handle) };
    if size == 0 || size > MAX_VERSION_INFO {
        return None;
    }
    let mut data = vec![0u8; size as usize];
    // SAFETY: `data` is exactly `size` bytes long.
    let ok = unsafe { GetFileVersionInfoW(wide.as_ptr(), 0, size, data.as_mut_ptr().cast()) };
    if ok == 0 {
        return None;
    }
    let root = [u16::from(b'\\'), 0];
    let mut ptr: *mut core::ffi::c_void = std::ptr::null_mut();
    let mut len = 0u32;
    // SAFETY: `data` holds a version block filled in above; `root` is
    // NUL-terminated. The returned pointer points into `data`.
    let ok = unsafe { VerQueryValueW(data.as_ptr().cast(), root.as_ptr(), &mut ptr, &mut len) };
    let start = data.as_ptr() as usize;
    let end = start + data.len();
    let need = std::mem::size_of::<VS_FIXEDFILEINFO>();
    if ok == 0
        || ptr.is_null()
        || (len as usize) < need
        || (ptr as usize) < start
        || (ptr as usize).saturating_add(need) > end
    {
        return None;
    }
    // SAFETY: bounds checked against `data` above; unaligned read.
    let info = unsafe { ptr.cast::<VS_FIXEDFILEINFO>().read_unaligned() };
    if info.dwSignature != 0xFEEF_04BD {
        return None;
    }
    let (ms, ls) = (info.dwFileVersionMS, info.dwFileVersionLS);
    let version = Version::new(
        u64::from(ms >> 16),
        u64::from(ms & 0xffff),
        u64::from(ls >> 16),
    );
    (version != Version::new(0, 0, 0)).then_some(version)
}

#[cfg(not(windows))]
pub(crate) fn file_version(_exe: &Path) -> Option<Version> {
    None
}

/// `state.app_exe`, if it is an existing `.exe` whose bytes equal the
/// helper's own exe. The helper is a hash-checked copy of the app that
/// started it, so this ties the exe to reopen to that app.
fn trusted_app_exe(updates: &Path, ops: &impl ProcessOps) -> Option<PathBuf> {
    let exe = PathBuf::from(UpdateState::load(updates).app_exe?);
    let plausible = exe.is_absolute()
        && exe
            .extension()
            .is_some_and(|x| x.eq_ignore_ascii_case("exe"))
        && exe.is_file();
    if !plausible {
        return None;
    }
    let own = ops.helper_exe()?;
    let app = digest(File::open(&exe).ok()?).ok()?;
    let helper = digest(File::open(own).ok()?).ok()?;
    (app == helper).then_some(exe)
}

/// What a helper run that did not fail ended with.
enum Applied {
    /// The installer exited with code 0.
    Installed(Version),
    /// The installer was still running at [`INSTALLER_WAIT_LIMIT`].
    StillRunning,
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
            let mut ops = RealOps::default();
            match run_apply(
                &req,
                current_version,
                data_dir,
                crate::keys::EMBEDDED_PUBLIC_KEYS,
                &mut ops,
            ) {
                Ok(()) => 0,
                Err(_) => 1,
            }
        }
        Err(()) => 2,
    };
    std::process::exit(code)
}

/// Helper core: validates, waits, verifies, installs, records the outcome.
pub(crate) fn run_apply<S: AsRef<str>>(
    req: &ApplyRequest,
    current_version: &str,
    data_dir: &Path,
    keys: &[S],
    ops: &mut impl ProcessOps,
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
    // Outcomes are recorded only for the installer the app itself marked as
    // pending, never for an arbitrary path from the command line.
    let state = UpdateState::load(&updates);
    let pending_version = state
        .pending
        .as_ref()
        .filter(|p| {
            p.path(&updates)
                .and_then(|pp| fs::canonicalize(pp).ok())
                .is_some_and(|pp| pp == path)
        })
        .and_then(|p| p.version())
        .filter(|v| {
            path.file_name()
                .and_then(|n| n.to_str())
                .and_then(version_from_installer_name)
                .as_ref()
                == Some(v)
        });

    // Lock before the app's lock disappears, then wait for the app to exit.
    let lock = open_locked(&path)?;
    let mut app_exe = None;
    let result = apply_steps(
        req,
        &current,
        &path,
        run_dir,
        &updates,
        keys,
        &lock,
        ops,
        &mut app_exe,
    );
    drop(lock);
    match result {
        Ok(Applied::Installed(version)) => {
            if req.restart
                && let Some(exe) = app_exe.filter(|e| e.is_file())
                && ops.file_version(&exe).is_none_or(|v| v >= version)
            {
                ops.relaunch_app(&exe);
            }
            Ok(())
        }
        // Installer still busy: leave the attempt "in progress", count
        // nothing and do not start a second copy of the app next to it.
        Ok(Applied::StillRunning) => Ok(()),
        Err((kind, error)) => {
            let mut state = UpdateState::load(&updates);
            if let Some(version) = &pending_version {
                state.record_failure(version, kind, now_unix(), &updates);
                let _ = state.save(&updates);
            }
            // `app_exe` is only set once the app has exited.
            if req.restart
                && let Some(exe) = app_exe.filter(|e| e.is_file())
            {
                ops.relaunch_app(&exe);
            }
            Err(error)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_steps<S: AsRef<str>>(
    req: &ApplyRequest,
    current: &Version,
    path: &Path,
    run_dir: &Path,
    updates: &Path,
    keys: &[S],
    lock: &File,
    ops: &mut impl ProcessOps,
    app_exe: &mut Option<PathBuf>,
) -> std::result::Result<Applied, (FailureKind, UpdateError)> {
    use FailureKind::{Permanent, Transient};
    if !ops.wait_for_exit(req.wait_pid, EXIT_DEADLINE) {
        return Err((
            Transient,
            UpdateError::Launch("uygulama zamanında kapanmadı".to_owned()),
        ));
    }
    // Bind the exe to reopen before the installer replaces it.
    *app_exe = trusted_app_exe(updates, ops);
    let (version, _sha) = verify_on_disk(lock, path, keys).map_err(|e| (Permanent, e))?;
    if version <= *current {
        return Err((
            Permanent,
            UpdateError::InvalidMetadata("kurulum dosyası daha yeni bir sürüm değil".to_owned()),
        ));
    }
    let args = installer_args(req.ui);
    ops.start_installer(path, run_dir, &args)
        .map_err(|e| match e {
            UpdateError::ElevationRequired => (Permanent, e),
            other => (Transient, other),
        })?;
    // The installer really started: now it counts as an attempt.
    let mut state = UpdateState::load(updates);
    state.attempt = Some(Stamp {
        version: version.to_string(),
        at: now_unix(),
    });
    let _ = state.save(updates);
    match ops.wait_installer(INSTALLER_WAIT_LIMIT) {
        Some(0) => Ok(Applied::Installed(version)),
        Some(code) => Err((
            Transient,
            UpdateError::Launch(format!("kurulum {code} koduyla bitti")),
        )),
        None => Ok(Applied::StillRunning),
    }
}

/// Removes leftover download directories under `data_dir/updates`, keeping
/// the pending install. Call it at startup after
/// [`crate::Updater::resume_pending`]. Does nothing in a portable copy
/// ([`crate::InstallKind`]), which must not touch the installed copy's state.
pub fn cleanup_stale_downloads(data_dir: &Path) {
    if crate::portable::InstallKind::detect() == crate::portable::InstallKind::Portable {
        return;
    }
    cleanup_stale_downloads_in(data_dir);
}

pub(crate) fn cleanup_stale_downloads_in(data_dir: &Path) {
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
pub(crate) fn spawn_installer(
    path: &Path,
    dir: &Path,
    args: &[&str],
) -> Result<std::process::Child> {
    use std::process::Command;
    const ERROR_ELEVATION_REQUIRED: i32 = 740;

    match Command::new(path).args(args).current_dir(dir).spawn() {
        Ok(child) => Ok(child),
        Err(e) if e.raw_os_error() == Some(ERROR_ELEVATION_REQUIRED) => {
            Err(UpdateError::ElevationRequired)
        }
        Err(e) => Err(UpdateError::Launch(short(e.to_string()))),
    }
}

#[cfg(not(windows))]
pub(crate) fn spawn_installer(
    _path: &Path,
    _dir: &Path,
    _args: &[&str],
) -> Result<std::process::Child> {
    Err(UpdateError::Unsupported)
}

/// Starts `exe` detached from this process (and, if allowed, outside any job
/// object that would kill it together with the app).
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
