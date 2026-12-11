//! GitHub release metadata and version comparison.

use semver::Version;
use serde::{Deserialize, Serialize};

use crate::error::{Result, UpdateError};

/// Installer asset naming used by cargo-packager's NSIS output:
/// `Flowy_<version>_x64-setup.exe`, e.g. `Flowy_0.2.0_x64-setup.exe`.
pub const INSTALLER_NAME_PATTERN: &str = "Flowy_<version>_x64-setup.exe";
/// Detached minisign signature asset = installer name + this suffix.
pub const SIGNATURE_SUFFIX: &str = ".sig";

/// Concrete installer asset name for `version`.
pub fn installer_asset_name(version: &Version) -> String {
    INSTALLER_NAME_PATTERN.replace("<version>", &version.to_string())
}

/// Subset of the GitHub "release" object we use.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct GithubRelease {
    pub tag_name: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default)]
    pub html_url: Option<String>,
    #[serde(default)]
    pub published_at: Option<String>,
    #[serde(default)]
    pub assets: Vec<GithubAsset>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct GithubAsset {
    pub name: String,
    pub browser_download_url: String,
    pub size: u64,
    /// GitHub-computed digest, e.g. `sha256:<hex>` (absent on old assets).
    #[serde(default)]
    pub digest: Option<String>,
}

/// One downloadable file of a release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseAsset {
    /// File name on GitHub.
    pub name: String,
    /// `browser_download_url` (github.com, redirects to the asset CDN).
    pub url: String,
    /// Size in bytes as announced by GitHub.
    pub size: u64,
    /// SHA-256 from GitHub's asset digest, when present.
    pub sha256: Option<[u8; 32]>,
}

/// A newer release that can be downloaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateInfo {
    /// Parsed release version (tag without the leading `v`).
    pub version: Version,
    /// Raw git tag, e.g. `v0.2.0`.
    pub tag: String,
    /// Release title.
    pub title: Option<String>,
    /// Release notes (Markdown).
    pub notes: String,
    /// Release page URL for a "details" link.
    pub html_url: Option<String>,
    /// ISO-8601 publication time.
    pub published_at: Option<String>,
    /// Windows installer asset.
    pub installer: ReleaseAsset,
    /// `<installer>.sig`, if the release has one. Download refuses without it.
    pub signature: Option<ReleaseAsset>,
}

/// Result of a check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckOutcome {
    /// Nothing to install. `latest` is the newest stable version seen, or
    /// `None` when there is no usable stable release (none published, or the
    /// "latest" one is a draft/prerelease).
    UpToDate {
        /// Newest stable version GitHub reported.
        latest: Option<Version>,
    },
    /// A newer stable version exists.
    Available(Box<UpdateInfo>),
}

pub(crate) fn parse_tag(tag: &str) -> Result<Version> {
    let raw = tag.trim();
    let raw = raw
        .strip_prefix('v')
        .or_else(|| raw.strip_prefix('V'))
        .unwrap_or(raw);
    Version::parse(raw)
        .map_err(|_| UpdateError::InvalidMetadata(format!("geçersiz sürüm etiketi: {tag}")))
}

fn parse_sha256(digest: Option<&str>) -> Result<Option<[u8; 32]>> {
    let Some(d) = digest else { return Ok(None) };
    let Some(hex) = d.strip_prefix("sha256:") else {
        // Unknown algorithm: ignore, the signature is the real gate.
        return Ok(None);
    };
    let bad = || UpdateError::InvalidMetadata("geçersiz SHA-256 özeti".to_owned());
    if hex.len() != 64 {
        return Err(bad());
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).map_err(|_| bad())?;
    }
    Ok(Some(out))
}

fn to_asset(a: &GithubAsset) -> Result<ReleaseAsset> {
    Ok(ReleaseAsset {
        name: a.name.clone(),
        url: a.browser_download_url.clone(),
        size: a.size,
        sha256: parse_sha256(a.digest.as_deref())?,
    })
}

/// Decides whether `release` is an update over `current`.
pub(crate) fn evaluate(release: &GithubRelease, current: &Version) -> Result<CheckOutcome> {
    if release.draft || release.prerelease {
        return Ok(CheckOutcome::UpToDate { latest: None });
    }
    let version = parse_tag(&release.tag_name)?;
    if !version.pre.is_empty() {
        return Ok(CheckOutcome::UpToDate { latest: None });
    }
    if version <= *current {
        return Ok(CheckOutcome::UpToDate {
            latest: Some(version),
        });
    }
    let installer_name = installer_asset_name(&version);
    let installer = release
        .assets
        .iter()
        .find(|a| a.name == installer_name)
        .ok_or_else(|| UpdateError::InstallerMissing(installer_name.clone()))?;
    let sig_name = format!("{installer_name}{SIGNATURE_SUFFIX}");
    let signature = release
        .assets
        .iter()
        .find(|a| a.name == sig_name)
        .map(to_asset)
        .transpose()?;
    Ok(CheckOutcome::Available(Box::new(UpdateInfo {
        installer: to_asset(installer)?,
        signature,
        version,
        tag: release.tag_name.clone(),
        title: release.name.clone(),
        notes: release.body.clone().unwrap_or_default(),
        html_url: release.html_url.clone(),
        published_at: release.published_at.clone(),
    })))
}
