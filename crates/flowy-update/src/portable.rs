//! Installed vs. portable detection.
//!
//! Only the per-user NSIS install can update itself. A portable copy (the zip
//! build, or any exe outside the install dir) still learns about new versions
//! from [`crate::Updater::check`], but download and install refuse with
//! [`crate::UpdateError::PortableUnsupported`].

use std::path::{Path, PathBuf};

/// Marker file the portable zip puts next to the exe.
pub const PORTABLE_MARKER: &str = "flowy-portable";

/// HKCU uninstall key written by the cargo-packager NSIS installer
/// (`Uninstall\<product name>`; the product name must stay "Flowy").
/// Verified with a real per-user install of 0.1.0 (cargo-packager 0.11.8):
/// `InstallLocation` = `"C:\Users\<user>\AppData\Local\Flowy"` (quoted).
pub const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Flowy";

/// Default per-user install dir under `%LOCALAPPDATA%`, used when the
/// uninstall key has no `InstallLocation` (NSIS `$LOCALAPPDATA\${PRODUCTNAME}`,
/// verified with a real install).
const DEFAULT_INSTALL_DIR: &str = "Flowy";

/// How the running app was deployed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallKind {
    /// Per-user NSIS install: self-update allowed.
    Installed,
    /// Portable copy: updates are reported, never installed.
    Portable,
}

impl InstallKind {
    /// Classifies the running exe. Anything that cannot be established as
    /// installed counts as portable.
    pub fn detect() -> Self {
        match std::env::current_exe() {
            Ok(exe) => classify(&exe, install_dir().as_deref()),
            Err(_) => Self::Portable,
        }
    }
}

/// Portable if the marker sits next to `exe`, or `exe` is not inside
/// `install_dir` (compared after resolving both paths).
pub(crate) fn classify(exe: &Path, install_dir: Option<&Path>) -> InstallKind {
    let Some(dir) = exe.parent() else {
        return InstallKind::Portable;
    };
    if std::fs::symlink_metadata(dir.join(PORTABLE_MARKER)).is_ok() {
        return InstallKind::Portable;
    }
    let resolved = install_dir.and_then(|i| Some((resolve(dir)?, resolve(i)?)));
    match resolved {
        Some((dir, install)) if dir.starts_with(&install) => InstallKind::Installed,
        _ => InstallKind::Portable,
    }
}

fn resolve(path: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(path).ok()
}

/// The per-user install dir: `InstallLocation` from the uninstall key, else
/// `%LOCALAPPDATA%\Flowy`.
fn install_dir() -> Option<PathBuf> {
    registry_install_location().or_else(|| {
        let local = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
        local.is_absolute().then(|| local.join(DEFAULT_INSTALL_DIR))
    })
}

/// Cleans a registry `InstallLocation` value (NSIS writes it quoted).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn parse_install_location(raw: &str) -> Option<PathBuf> {
    let s = raw.trim_end_matches('\0').trim().trim_matches('"').trim();
    let path = PathBuf::from(s);
    (!s.is_empty() && path.is_absolute()).then_some(path)
}

#[cfg(windows)]
fn registry_install_location() -> Option<PathBuf> {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let key = wide(UNINSTALL_KEY);
    let value = wide("InstallLocation");
    let mut buf = vec![0u16; 2048];
    let mut bytes = (buf.len() * 2) as u32;
    // SAFETY: key/value are NUL-terminated; `bytes` is the buffer size in bytes.
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if rc != 0 {
        return None;
    }
    let len = (bytes as usize / 2).min(buf.len());
    parse_install_location(&String::from_utf16(&buf[..len]).ok()?)
}

#[cfg(not(windows))]
fn registry_install_location() -> Option<PathBuf> {
    None
}
