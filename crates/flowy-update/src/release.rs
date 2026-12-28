//! GitHub release metadata and version comparison.

use semver::Version;
use serde::{Deserialize, Serialize};

use crate::error::{Result, UpdateError, short};

/// Installer asset naming used by cargo-packager's NSIS output:
/// `Flowy_<version>_x64-setup.exe`, e.g. `Flowy_0.2.0_x64-setup.exe`.
pub const INSTALLER_NAME_PATTERN: &str = "Flowy_<version>_x64-setup.exe";
/// Detached minisign signature asset = installer name + this suffix.
pub const SIGNATURE_SUFFIX: &str = ".sig";

/// Concrete installer asset name for `version`.
pub fn installer_asset_name(version: &Version) -> String {
    INSTALLER_NAME_PATTERN.replace("<version>", &version.to_string())
}

/// Inverse of [`installer_asset_name`]: only exact, stable `X.Y.Z` names.
pub(crate) fn version_from_installer_name(name: &str) -> Option<Version> {
    let v = name
        .strip_prefix("Flowy_")?
        .strip_suffix("_x64-setup.exe")?;
    let version = Version::parse(v).ok()?;
    (version.pre.is_empty() && version.build.is_empty() && installer_asset_name(&version) == name)
        .then_some(version)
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
    /// Crate-private: URLs from the API are never handed to the UI.
    pub(crate) url: String,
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
    /// Git tag, e.g. `v0.2.0` (control characters removed, length capped).
    pub tag: String,
    /// Release title, single line, length capped.
    pub title: Option<String>,
    /// Release notes as **plain text**: control characters removed, every
    /// URL replaced, at most [`MAX_NOTES_BYTES`]. Render as plain text only.
    pub notes: String,
    /// Release page URL, only if it is on [`RELEASE_PAGE_PREFIX`]; this is the
    /// single link the UI may show.
    pub html_url: Option<String>,
    /// ISO-8601 publication time (length capped).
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
    /// A newer release is tagged but its installer is not uploaded yet.
    /// Not an error: show nothing, the next check will pick it up.
    NotYetAvailable {
        /// The tagged version.
        version: Version,
    },
    /// A newer version exists but was just launched (install may still be
    /// running) or failed to apply recently; it is not offered again before
    /// `retry_after_unix`. Show nothing or a quiet hint.
    Deferred {
        /// The version being held back.
        version: Version,
        /// Unix time after which it is offered again.
        retry_after_unix: u64,
    },
}

/// Release notes cap, in bytes.
pub const MAX_NOTES_BYTES: usize = 8 * 1024;
/// The only URL prefix passed through to the UI.
pub const RELEASE_PAGE_PREFIX: &str = "https://github.com/alperensu/flowy/releases/";
const LINK_REMOVED: &str = "[bağlantı kaldırıldı]";

/// Schemes that must never survive into UI text, with or without `//`.
const SCHEMES: &[&str] = &[
    "http:",
    "https:",
    "javascript:",
    "file:",
    "data:",
    "vbscript:",
    "mailto:",
    "ftp:",
];

/// `true` if a whitespace-free token looks like a link: any `scheme://`, a
/// dangerous scheme, `www.`, or a bare domain such as `evil.example/x`.
fn looks_like_link(token: &str) -> bool {
    let core = token.trim_matches(|c: char| !c.is_alphanumeric());
    let lower = token.to_lowercase();
    if lower.contains("://") || lower.contains("www.") {
        return true;
    }
    let inner = lower.trim_start_matches(|c: char| !c.is_alphanumeric());
    if SCHEMES
        .iter()
        .any(|s| inner.starts_with(s) || lower.contains(&format!("({s}")))
    {
        return true;
    }
    // Bare domain: host part before any '/', '?', '#' or ':'.
    let host = core
        .split(['/', '?', '#', ':', '(', ')', '[', ']'])
        .find(|part| part.contains('.'))
        .unwrap_or("");
    let labels: Vec<&str> = host.split('.').collect();
    labels.len() >= 2
        && labels
            .iter()
            .all(|l| !l.is_empty() && l.chars().all(|c| c.is_alphanumeric() || c == '-'))
        && labels
            .last()
            .is_some_and(|tld| tld.chars().count() >= 2 && tld.chars().all(char::is_alphabetic))
}

/// Replaces every link-like token; whitespace is preserved.
pub(crate) fn scrub_links(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for piece in text.split_inclusive(char::is_whitespace) {
        let token = piece.trim_end_matches(char::is_whitespace);
        if !token.is_empty() && looks_like_link(token) {
            out.push_str(LINK_REMOVED);
            out.push_str(&piece[token.len()..]);
        } else {
            out.push_str(piece);
        }
    }
    out
}

/// Turns untrusted release notes into capped plain text without links.
pub(crate) fn sanitize_notes(raw: &str) -> String {
    let text = raw.replace("\r\n", "\n");
    let cleaned: String = scrub_links(&text)
        .chars()
        .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
        .collect();
    cap_bytes(cleaned.trim(), MAX_NOTES_BYTES)
}

/// Single-line, link-free, capped text (titles).
pub(crate) fn sanitize_line(raw: &str) -> String {
    short(scrub_links(&short(raw)).trim())
}

fn cap_bytes(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_owned();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

pub(crate) fn release_page(url: Option<&str>) -> Option<String> {
    url.filter(|u| {
        u.starts_with(RELEASE_PAGE_PREFIX)
            && u.len() <= 200
            && u.bytes().all(|b| b.is_ascii_graphic())
    })
    .map(str::to_owned)
}

/// Parses a tag; build metadata (`+…`) is dropped so it can never make a
/// version newer.
pub(crate) fn parse_tag(tag: &str) -> Result<Version> {
    let raw = tag.trim();
    let raw = raw
        .strip_prefix('v')
        .or_else(|| raw.strip_prefix('V'))
        .unwrap_or(raw);
    let mut v = Version::parse(raw).map_err(|_| {
        UpdateError::InvalidMetadata(short(format!("geçersiz sürüm etiketi: {tag}")))
    })?;
    v.build = semver::BuildMetadata::EMPTY;
    Ok(v)
}

pub(crate) fn parse_sha256(digest: Option<&str>) -> Result<Option<[u8; 32]>> {
    let Some(d) = digest else { return Ok(None) };
    let Some(hex) = d.strip_prefix("sha256:") else {
        // Unknown algorithm: ignore, the signature is the real gate.
        return Ok(None);
    };
    let bad = || UpdateError::InvalidMetadata("geçersiz SHA-256 özeti".to_owned());
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(bad());
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).map_err(|_| bad())?;
    }
    Ok(Some(out))
}

pub(crate) fn to_asset(a: &GithubAsset) -> Result<ReleaseAsset> {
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
    let Some(installer) = release.assets.iter().find(|a| a.name == installer_name) else {
        return Ok(CheckOutcome::NotYetAvailable { version });
    };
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
        tag: short(&release.tag_name),
        title: release.name.as_deref().map(sanitize_line),
        notes: sanitize_notes(release.body.as_deref().unwrap_or_default()),
        html_url: release_page(release.html_url.as_deref()),
        published_at: release.published_at.as_deref().map(short),
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installer_name_roundtrip() {
        let v = Version::new(1, 2, 3);
        assert_eq!(
            version_from_installer_name(&installer_asset_name(&v)),
            Some(v)
        );
        for bad in [
            "Flowy_1.2_x64-setup.exe",
            "Flowy_1.2.3-rc.1_x64-setup.exe",
            "Flowy_01.2.3_x64-setup.exe",
            "flowy_1.2.3_x64-setup.exe",
            "Flowy_1.2.3_x64-setup.exe.sig",
        ] {
            assert_eq!(version_from_installer_name(bad), None, "{bad}");
        }
    }

    #[test]
    fn shared_release_selects_only_the_windows_installer_and_signature() {
        let version = Version::new(0, 5, 11);
        let installer = installer_asset_name(&version);
        let signature = format!("{installer}{SIGNATURE_SUFFIX}");
        let asset = |name: &str| GithubAsset {
            name: name.to_owned(),
            browser_download_url: format!(
                "https://github.com/alperensu/flowy/releases/download/v0.5.11/{name}"
            ),
            size: 1024,
            digest: None,
        };
        let release = GithubRelease {
            tag_name: "v0.5.11".to_owned(),
            name: None,
            body: None,
            draft: false,
            prerelease: false,
            html_url: None,
            published_at: None,
            assets: vec![
                asset("flowy-0.5.11-arm64-v8a.apk"),
                asset("SHA256SUMS.txt"),
                asset(&installer),
                asset("flowy-0.5.11-x86_64.apk"),
                asset(&signature),
            ],
        };
        let outcome = evaluate(&release, &Version::new(0, 5, 10)).unwrap();
        let CheckOutcome::Available(update) = outcome else {
            panic!("{outcome:?}")
        };
        assert_eq!(update.version, version);
        assert_eq!(update.installer.name, installer);
        assert_eq!(update.signature.unwrap().name, signature);
    }

    #[test]
    fn build_metadata_never_makes_newer() {
        let v = parse_tag("v1.0.0+evil").unwrap();
        assert_eq!(v, Version::new(1, 0, 0));
    }

    #[test]
    fn non_ascii_digest_is_rejected_without_panic() {
        let weird = format!("sha256:{}", "é".repeat(32));
        assert_eq!(weird.len(), 7 + 64);
        assert!(parse_sha256(Some(&weird)).is_err());
        assert!(parse_sha256(Some(&format!("sha256:{}", "a".repeat(64)))).is_ok());
    }

    #[test]
    fn notes_are_plain_capped_and_linkless() {
        let raw = "İmza hatası mı? [Buradan](https://evil.example/x) indir\r\nya da HTTP://a.b www.c.d\u{1b}[31m";
        let out = sanitize_notes(raw);
        assert!(!out.to_ascii_lowercase().contains("http"));
        assert!(!out.contains("evil") && !out.contains("www.") && !out.contains('\u{1b}'));
        assert!(out.contains("İmza hatası mı?") && out.contains('\n'));
        let long = "ş".repeat(MAX_NOTES_BYTES);
        assert!(sanitize_notes(&long).len() <= MAX_NOTES_BYTES + '…'.len_utf8());
        for bad in [
            "evil.example/x",
            "git.io",
            "(EVIL.COM)",
            "javascript:alert(1)",
            "file:///C:/x.exe",
            "data:text/html,x",
            "[tıkla](javascript:x)",
            "şüpheli.com.tr",
        ] {
            let out = sanitize_notes(&format!("bak {bad} şimdi"));
            assert_eq!(out, format!("bak {LINK_REMOVED} şimdi"), "{bad}");
        }
        for keep in ["sürüm 0.2.0", "hız: 2x", "Teşekkürler.", "a.b"] {
            assert_eq!(sanitize_notes(keep), keep);
        }
        assert_eq!(
            sanitize_line("Flowy 0.2 evil.com"),
            format!("Flowy 0.2 {LINK_REMOVED}")
        );
    }

    #[test]
    fn only_release_page_url_passes() {
        assert!(
            release_page(Some(
                "https://github.com/alperensu/flowy/releases/tag/v1.0.0"
            ))
            .is_some()
        );
        assert!(release_page(Some("https://evil.example/")).is_none());
        assert!(
            release_page(Some(
                "https://github.com/alperensu/flowy/releases/../../x y"
            ))
            .is_none()
        );
    }
}
