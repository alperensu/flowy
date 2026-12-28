//! Android in-app updater: release selection, hash verification and the
//! download. Platform-independent (no JNI), so it is unit-tested on the host.
//!
//! The releases list includes shared stable releases (`vX.Y.Z`) and legacy
//! Android pre-releases (`vX.Y.Z-android.N`). Authenticity is enforced twice: the APK's
//! SHA-256 must equal both GitHub's asset digest and its line in
//! `SHA256SUMS.txt`, and the platform layer checks that the APK is signed with
//! the running app's own certificate before it is handed to the installer.
//!
//! The shared version name is equivalent to `X.Y.Z-android.1` for ordering.
//! `versionCode` increases on every new Android version.

use std::cmp::Ordering;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use reqwest::StatusCode;
use reqwest::header::{ACCEPT, CONTENT_RANGE, RANGE};
use semver::Version;
use sha2::{Digest, Sha256};

use crate::error::{Result, UpdateError, short};
use crate::net::{Endpoints, build_async_client, build_client, map_reqwest};
use crate::release::{
    GithubAsset, GithubRelease, ReleaseAsset, parse_sha256, release_page, sanitize_notes, to_asset,
};
use crate::verify::CancelToken;

/// Releases list, including legacy pre-releases omitted from `/latest`.
/// Only this first page (100 newest releases) is read: Android releases are newest-first
/// and the project publishes far fewer than 100 releases between two Android builds.
pub const RELEASES_API: &str = "https://api.github.com/repos/alperensu/flowy/releases?per_page=100";
/// APK size cap in bytes (same cap as the Windows installer).
pub const MAX_APK_BYTES: u64 = 200 * 1024 * 1024;
/// Every asset must be served from exactly this repository path (`<prefix><tag>/<name>`);
/// the CDN hosts only appear as redirect hops.
pub const RELEASE_DOWNLOAD_PREFIX: &str = "https://github.com/alperensu/flowy/releases/download/";
/// File that lists the SHA-256 of release assets, including the APKs.
pub const SUMS_ASSET_NAME: &str = "SHA256SUMS.txt";

const MAX_SUMS_BYTES: u64 = 64 * 1024;
const MAX_RELEASES_BYTES: u64 = 8 * 1024 * 1024;
const METADATA_TIMEOUT: Duration = Duration::from_secs(20);
const ATTEMPTS: u32 = 3;
const CHUNK: usize = 64 * 1024;

/// CPU architectures an Android APK is published for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AndroidAbi {
    /// `arm64-v8a` (nearly every phone).
    Arm64V8a,
    /// `x86_64` (emulators, some tablets).
    X86_64,
}

impl AndroidAbi {
    /// Maps one `Build.SUPPORTED_ABIS` entry; unknown ABIs have no APK.
    pub fn from_abi(abi: &str) -> Option<Self> {
        match abi.trim() {
            "arm64-v8a" => Some(Self::Arm64V8a),
            "x86_64" => Some(Self::X86_64),
            _ => None,
        }
    }

    /// Name used in the asset file name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Arm64V8a => "arm64-v8a",
            Self::X86_64 => "x86_64",
        }
    }
}

/// Ordered by semver core, then by Android counter (1 for a shared release).
#[derive(Debug, Clone)]
pub struct AndroidVersion {
    /// `major.minor.patch` without pre-release or build parts.
    pub core: Version,
    /// Android release counter (`android.<N>`), at least 1.
    pub build: u64,
    // Preserve the spelling for display and asset names, independently of ordering.
    plain: bool,
}

impl Ord for AndroidVersion {
    fn cmp(&self, other: &Self) -> Ordering {
        (&self.core, self.build).cmp(&(&other.core, other.build))
    }
}

impl PartialOrd for AndroidVersion {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for AndroidVersion {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for AndroidVersion {}

impl AndroidVersion {
    /// Parses a plain or legacy `versionName`, optionally prefixed with `v`.
    /// Anything else (other pre-release names, build metadata, `N` = 0 or with
    /// leading zeros, extra segments) is rejected.
    pub fn parse(raw: &str) -> Option<Self> {
        let raw = raw.strip_prefix('v').unwrap_or(raw);
        let v = Version::parse(raw).ok()?;
        if !v.build.is_empty() {
            return None;
        }
        let plain = v.pre.is_empty();
        let build = if plain {
            1
        } else {
            let n = v.pre.as_str().strip_prefix("android.")?;
            if n.starts_with('0') || !n.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            n.parse().ok()?
        };
        Some(Self {
            core: Version::new(v.major, v.minor, v.patch),
            build,
            plain,
        })
    }

    /// Asset file name of this version for `abi`: `flowy-<version>-<abi>.apk`.
    pub fn apk_name(&self, abi: AndroidAbi) -> String {
        format!("flowy-{self}-{}.apk", abi.as_str())
    }
}

impl fmt::Display for AndroidVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.plain {
            write!(f, "{}", self.core)
        } else {
            write!(f, "{}-android.{}", self.core, self.build)
        }
    }
}

/// A newer Android release that can be downloaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AndroidUpdate {
    /// Release version.
    pub version: AndroidVersion,
    /// Git tag.
    pub tag: String,
    /// Release notes as plain text (control characters and links removed).
    pub notes: String,
    /// Release page, only if it is on the project's release URL.
    pub html_url: Option<String>,
    /// The APK for this device's ABI.
    pub apk: ReleaseAsset,
    /// `SHA256SUMS.txt` of the release.
    pub sums: ReleaseAsset,
}

/// Result of an Android update check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AndroidCheck {
    /// Running version is the newest (or newer than anything published).
    UpToDate {
        /// Highest Android version seen, if any.
        latest: Option<AndroidVersion>,
    },
    /// A newer release with all needed assets.
    Available(Box<AndroidUpdate>),
    /// A newer release is tagged but its APK or checksum file is missing.
    NotYetAvailable(AndroidVersion),
}

/// A shared tag only counts if it has this device's APK. A legacy tag
/// explicitly announces Android, so a missing APK can still mean an upload is pending.
pub(crate) fn evaluate_android(
    releases: &[GithubRelease],
    current: &AndroidVersion,
    abi: AndroidAbi,
) -> Result<AndroidCheck> {
    let mut found: Vec<(AndroidVersion, &GithubRelease)> = releases
        .iter()
        .filter(|r| !r.draft)
        .filter_map(|r| AndroidVersion::parse(&r.tag_name).map(|v| (v, r)))
        // `v` + display must round-trip, so odd spellings never match an asset name.
        .filter(|(v, r)| r.tag_name == format!("v{v}"))
        .filter(|(v, r)| {
            let apk_name = v.apk_name(abi);
            !v.plain || (!r.prerelease && r.assets.iter().any(|a| a.name == apk_name))
        })
        .collect();
    // Prefer the shared release when both tags describe the same version.
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.0.plain.cmp(&a.0.plain)));
    let Some((latest, _)) = found.first() else {
        return Ok(AndroidCheck::UpToDate { latest: None });
    };
    if latest <= current {
        return Ok(AndroidCheck::UpToDate {
            latest: Some(latest.clone()),
        });
    }
    for (version, release) in found.iter().take_while(|(v, _)| v > current) {
        let apk_name = version.apk_name(abi);
        let apk = release.assets.iter().find(|a| a.name == apk_name);
        let sums = release.assets.iter().find(|a| a.name == SUMS_ASSET_NAME);
        let (Some(apk), Some(sums)) = (apk, sums) else {
            continue;
        };
        // Defence in depth: the API must point into this very repository and tag.
        let pinned = |a: &GithubAsset| {
            a.browser_download_url
                == format!("{RELEASE_DOWNLOAD_PREFIX}{}/{}", release.tag_name, a.name)
        };
        if !pinned(apk) || !pinned(sums) {
            continue;
        }
        return Ok(AndroidCheck::Available(Box::new(AndroidUpdate {
            version: version.clone(),
            tag: short(&release.tag_name),
            notes: strip_format_chars(&sanitize_notes(release.body.as_deref().unwrap_or_default())),
            html_url: release_page(release.html_url.as_deref()),
            apk: to_asset(apk)?,
            sums: to_asset(sums)?,
        })));
    }
    Ok(AndroidCheck::NotYetAvailable(latest.clone()))
}

/// Unicode general category `Cf` (format characters), complete for Unicode 16: soft hyphen,
/// Arabic/Syriac number marks, bidi controls and overrides, zero-width marks, invisible math
/// operators, interlinear annotation, tag characters, and the script-specific format controls.
fn is_format_char(c: char) -> bool {
    matches!(c as u32,
        0x00AD | 0x0600..=0x0605 | 0x061C | 0x06DD | 0x070F | 0x0890..=0x0891 | 0x08E2
        | 0x180E | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x2064 | 0x2066..=0x206F
        | 0xFEFF | 0xFFF9..=0xFFFB | 0x110BD | 0x110CD | 0x13430..=0x1343F
        | 0x1BCA0..=0x1BCA3 | 0x1D173..=0x1D17A | 0xE0001 | 0xE0020..=0xE007F)
}

/// Removes invisible Unicode format characters (category `Cf`: bidi overrides, zero-width marks, …)
/// from notes, except U+200D (ZWJ), which emoji need.
pub(crate) fn strip_format_chars(text: &str) -> String {
    text.chars()
        .filter(|&c| c == '\u{200D}' || !is_format_char(c))
        .collect()
}

/// Transient failures are retried (and a partial download resumed).
fn is_transient(e: &UpdateError) -> bool {
    matches!(e, UpdateError::Network(_) | UpdateError::Io(_))
        || matches!(e, UpdateError::HttpStatus(c) if (500..=599).contains(c))
}

/// GitHub rate limiting: 429, or 403 with an exhausted quota / `Retry-After`.
fn rate_limit(status: StatusCode, h: &reqwest::header::HeaderMap) -> Option<UpdateError> {
    let limited = status == StatusCode::TOO_MANY_REQUESTS
        || (status == StatusCode::FORBIDDEN
            && (h
                .get("x-ratelimit-remaining")
                .is_some_and(|v| v.as_bytes() == b"0")
                || h.contains_key("retry-after")));
    let num = |n: &str| {
        h.get(n)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok())
    };
    limited.then(|| UpdateError::RateLimited {
        reset_unix: num("x-ratelimit-reset"),
        retry_after_secs: num("retry-after"),
    })
}

/// Parses `SHA256SUMS.txt` (`<64 hex>  <name>` or `<64 hex> *<name>`); lines
/// that do not fit are ignored.
pub fn parse_sha256sums(text: &str) -> Vec<(String, [u8; 32])> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim_end_matches('\r');
            let (hex, rest) = line.split_once(char::is_whitespace)?;
            let hash = parse_sha256(Some(&format!("sha256:{hex}")))
                .ok()
                .flatten()?;
            let name = rest.trim_start();
            let name = name.strip_prefix('*').unwrap_or(name);
            (!name.is_empty()).then(|| (name.to_owned(), hash))
        })
        .collect()
}

/// The hash `asset` must have: GitHub's asset digest and the `SHA256SUMS.txt`
/// line must both exist and agree. Missing either, a duplicate line with a
/// different hash, or a mismatch is an error.
pub fn expected_hash(sums_text: &str, asset: &ReleaseAsset) -> Result<[u8; 32]> {
    let digest = asset
        .sha256
        .ok_or_else(|| UpdateError::InvalidMetadata("GitHub SHA-256 özeti yok".to_owned()))?;
    let lines: Vec<[u8; 32]> = parse_sha256sums(sums_text)
        .into_iter()
        .filter(|(name, _)| *name == asset.name)
        .map(|(_, h)| h)
        .collect();
    let Some(first) = lines.first() else {
        return Err(UpdateError::InvalidMetadata(
            "SHA256SUMS.txt içinde APK satırı yok".to_owned(),
        ));
    };
    if lines.iter().any(|h| h != first) || *first != digest {
        return Err(UpdateError::HashMismatch);
    }
    Ok(digest)
}

fn sha256_file(path: &Path, cancel: &CancelToken) -> Result<[u8; 32]> {
    let mut f = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; CHUNK];
    loop {
        if cancel.is_cancelled() {
            return Err(UpdateError::Cancelled);
        }
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().into())
}

/// Update client for Android. Blocking: call from a worker thread.
pub struct AndroidUpdater {
    client: reqwest::blocking::Client,
    /// Used for the APK body: a per-read idle timeout instead of a whole-download timeout.
    async_client: reqwest::Client,
    endpoints: Endpoints,
    releases_url: String,
}

impl AndroidUpdater {
    /// Production client: https only, GitHub hosts only (redirects included).
    pub fn new() -> Result<Self> {
        let endpoints = Endpoints::github();
        Ok(Self {
            client: build_client(&endpoints)?,
            async_client: build_async_client(&endpoints)?,
            endpoints,
            releases_url: RELEASES_API.to_owned(),
        })
    }

    #[cfg(test)]
    pub(crate) fn with_endpoints(endpoints: Endpoints, releases_url: String) -> Result<Self> {
        Ok(Self {
            client: build_client(&endpoints)?,
            async_client: build_async_client(&endpoints)?,
            endpoints,
            releases_url,
        })
    }

    /// GET with a size cap; network errors and 5xx are retried with backoff.
    fn get_limited(&self, url: &str, limit: u64) -> Result<Vec<u8>> {
        let mut attempt = 0;
        loop {
            match self.get_once(url, limit) {
                Err(e) if is_transient(&e) && attempt + 1 < ATTEMPTS => {
                    attempt += 1;
                    std::thread::sleep(Duration::from_millis(1500 * u64::from(attempt)));
                }
                other => return other,
            }
        }
    }

    fn get_once(&self, url: &str, limit: u64) -> Result<Vec<u8>> {
        let url = self.endpoints.parse_checked(url)?;
        let resp = self
            .client
            .get(url)
            .timeout(METADATA_TIMEOUT)
            .header(
                ACCEPT,
                "application/octet-stream, application/vnd.github+json",
            )
            .send()
            .map_err(map_reqwest)?;
        let status = resp.status();
        if let Some(e) = rate_limit(status, resp.headers()) {
            return Err(e);
        }
        if !status.is_success() {
            return Err(UpdateError::HttpStatus(status.as_u16()));
        }
        let mut body = Vec::new();
        resp.take(limit + 1)
            .read_to_end(&mut body)
            .map_err(|e| UpdateError::Network(short(e.to_string())))?;
        if body.len() as u64 > limit {
            return Err(UpdateError::TooLarge { limit });
        }
        Ok(body)
    }

    /// Reads the releases list and decides whether `current` (the running
    /// `versionName`) is outdated. A `current` that is not an Android version
    /// name is an error.
    pub fn check(&self, current: &str, abi: AndroidAbi) -> Result<AndroidCheck> {
        let current = AndroidVersion::parse(current).ok_or_else(|| {
            UpdateError::InvalidMetadata(short(format!("geçersiz uygulama sürümü: {current}")))
        })?;
        let body = self.get_limited(&self.releases_url, MAX_RELEASES_BYTES)?;
        let releases: Vec<GithubRelease> = serde_json::from_slice(&body)
            .map_err(|e| UpdateError::InvalidMetadata(short(e.to_string())))?;
        evaluate_android(&releases, &current, abi)
    }

    /// Downloads the APK into `dir` (resuming a partial file, up to three
    /// attempts) and returns its path only after the size and the SHA-256
    /// (digest AND `SHA256SUMS.txt`) check out. On any failure the files are
    /// removed (except a partial file after a transient network error, which
    /// the next call resumes). `progress(done, total)` is called per chunk.
    pub fn download_verified(
        &self,
        update: &AndroidUpdate,
        dir: &Path,
        cancel: &CancelToken,
        progress: &mut dyn FnMut(u64, u64),
    ) -> Result<PathBuf> {
        let total = update.apk.size;
        if total == 0 || total > MAX_APK_BYTES {
            return Err(UpdateError::TooLarge {
                limit: MAX_APK_BYTES,
            });
        }
        // Checksums first: nothing is downloaded for a release we would refuse.
        let sums = self.get_limited(&update.sums.url, MAX_SUMS_BYTES)?;
        let sums = String::from_utf8_lossy(&sums);
        let expected = expected_hash(&sums, &update.apk)?;

        fs::create_dir_all(dir)?;
        let name = &update.apk.name;
        if name.contains(['/', '\\']) || name.starts_with('.') || !name.ends_with(".apk") {
            return Err(UpdateError::InvalidMetadata("geçersiz APK adı".to_owned()));
        }
        let part = dir.join(format!("{name}.part"));
        let done = dir.join(name);
        let _ = fs::remove_file(&done);

        let mut last: Option<UpdateError> = None;
        for attempt in 0..ATTEMPTS {
            if attempt > 0 {
                std::thread::sleep(Duration::from_millis(1500 * u64::from(attempt)));
            }
            if cancel.is_cancelled() {
                let _ = fs::remove_file(&part);
                return Err(UpdateError::Cancelled);
            }
            match self.fetch_part(&update.apk, &part, cancel, progress) {
                Ok(()) => {
                    last = None;
                    break;
                }
                // Transient: keep the partial file, retry/resume.
                Err(e) if is_transient(&e) => last = Some(e),
                Err(e) => {
                    let _ = fs::remove_file(&part);
                    return Err(e);
                }
            }
        }
        if let Some(e) = last {
            return Err(e);
        }
        let verify = (|| {
            if fs::metadata(&part)?.len() != total {
                return Err(UpdateError::SizeMismatch);
            }
            if sha256_file(&part, cancel)? != expected {
                return Err(UpdateError::HashMismatch);
            }
            fs::rename(&part, &done)?;
            Ok(())
        })();
        if let Err(e) = verify {
            let _ = fs::remove_file(&part);
            let _ = fs::remove_file(&done);
            return Err(e);
        }
        Ok(done)
    }

    /// One attempt: fills `part` up to the asset size, resuming with `Range`.
    fn fetch_part(
        &self,
        asset: &ReleaseAsset,
        part: &Path,
        cancel: &CancelToken,
        progress: &mut dyn FnMut(u64, u64),
    ) -> Result<()> {
        let total = asset.size;
        let mut have = fs::metadata(part).map(|m| m.len()).unwrap_or(0);
        if have > total {
            let _ = fs::remove_file(part);
            have = 0;
        }
        if have == total {
            progress(total, total);
            return Ok(());
        }
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        rt.block_on(self.stream_part(asset, part, have, cancel, progress))
    }

    async fn stream_part(
        &self,
        asset: &ReleaseAsset,
        part: &Path,
        mut have: u64,
        cancel: &CancelToken,
        progress: &mut dyn FnMut(u64, u64),
    ) -> Result<()> {
        let total = asset.size;
        let idle = crate::verify::IDLE_TIMEOUT;
        let url = self.endpoints.parse_checked(&asset.url)?;
        let mut req = self.async_client.get(url);
        if have > 0 {
            req = req.header(RANGE, format!("bytes={have}-"));
        }
        let mut resp = tokio::time::timeout(idle, req.send())
            .await
            .map_err(|_| UpdateError::Network("zaman aşımı".to_owned()))?
            .map_err(map_reqwest)?;
        let status = resp.status();
        if let Some(e) = rate_limit(status, resp.headers()) {
            return Err(e);
        }
        let append = match status {
            StatusCode::OK => false,
            StatusCode::PARTIAL_CONTENT => {
                let start = resp
                    .headers()
                    .get(CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.strip_prefix("bytes "))
                    .and_then(|v| v.split(['-', '/']).next())
                    .and_then(|v| v.parse::<u64>().ok());
                if start != Some(have) {
                    let _ = fs::remove_file(part);
                    return Err(UpdateError::Network("kısmi yanıt uyuşmuyor".to_owned()));
                }
                true
            }
            StatusCode::RANGE_NOT_SATISFIABLE => {
                let _ = fs::remove_file(part);
                return Err(UpdateError::Network(
                    "indirme yeniden başlatılıyor".to_owned(),
                ));
            }
            s => return Err(UpdateError::HttpStatus(s.as_u16())),
        };
        if let Some(len) = resp.content_length() {
            let expect = if append { total - have } else { total };
            if len > MAX_APK_BYTES || len != expect {
                let _ = fs::remove_file(part);
                return Err(UpdateError::SizeMismatch);
            }
        }
        let mut out = if append {
            OpenOptions::new().append(true).open(part)?
        } else {
            have = 0;
            File::create(part)?
        };
        // Per-read idle timeout: a slow but moving download never times out as a whole.
        loop {
            if cancel.is_cancelled() {
                return Err(UpdateError::Cancelled);
            }
            let chunk = tokio::time::timeout(idle, resp.chunk())
                .await
                .map_err(|_| UpdateError::Network("zaman aşımı".to_owned()))?
                .map_err(map_reqwest)?;
            let Some(chunk) = chunk else { break };
            have += chunk.len() as u64;
            if have > total {
                return Err(UpdateError::TooLarge { limit: total });
            }
            out.write_all(&chunk)?;
            progress(have, total);
        }
        out.flush()?;
        if have < total {
            return Err(UpdateError::Network("bağlantı yarıda kesildi".to_owned()));
        }
        Ok(())
    }
}

/// Deletes everything in the update cache directory (finished and partial APKs).
pub fn clear_dir(dir: &Path) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_file() {
            let _ = fs::remove_file(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::release::GithubAsset;
    use std::sync::{Arc, Mutex};
    use std::thread;
    use tiny_http::{Header, Response, Server};

    fn hex(h: &[u8; 32]) -> String {
        h.iter().map(|b| format!("{b:02x}")).collect()
    }

    fn asset(name: &str, digest: Option<[u8; 32]>) -> GithubAsset {
        GithubAsset {
            name: name.to_owned(),
            browser_download_url: format!(
                "https://github.com/alperensu/flowy/releases/download/x/{name}"
            ),
            size: 10,
            digest: digest.map(|d| format!("sha256:{}", hex(&d))),
        }
    }

    fn release(tag: &str, draft: bool, assets: Vec<GithubAsset>) -> GithubRelease {
        GithubRelease {
            tag_name: tag.to_owned(),
            name: None,
            body: Some("Notlar https://evil.example/x".to_owned()),
            draft,
            prerelease: tag.contains("-android."),
            html_url: Some(format!(
                "https://github.com/alperensu/flowy/releases/tag/{tag}"
            )),
            published_at: None,
            // Real releases serve every asset from `<prefix><tag>/<name>`.
            assets: assets
                .into_iter()
                .map(|mut a| {
                    a.browser_download_url = format!("{RELEASE_DOWNLOAD_PREFIX}{tag}/{}", a.name);
                    a
                })
                .collect(),
        }
    }

    fn full(tag: &str) -> GithubRelease {
        let v = AndroidVersion::parse(tag).unwrap();
        release(
            tag,
            false,
            vec![
                asset(&v.apk_name(AndroidAbi::Arm64V8a), Some([1; 32])),
                asset(&v.apk_name(AndroidAbi::X86_64), Some([2; 32])),
                asset(SUMS_ASSET_NAME, Some([3; 32])),
            ],
        )
    }

    fn cur(s: &str) -> AndroidVersion {
        AndroidVersion::parse(s).unwrap()
    }

    #[test]
    fn only_legacy_android_prereleases_are_eligible() {
        let mut staged = full("v0.5.13");
        staged.prerelease = true;
        let legacy = full("v0.5.12-android.1");
        let out =
            evaluate_android(&[staged, legacy], &cur("0.5.11"), AndroidAbi::Arm64V8a).unwrap();
        assert!(matches!(out, AndroidCheck::Available(u) if u.tag == "v0.5.12-android.1"));
    }

    #[test]
    fn tag_parsing_accepts_plain_and_legacy_versions() {
        assert_eq!(cur("v0.4.1").to_string(), "0.4.1");
        assert_eq!(cur("v0.4.1-android.2").build, 2);
        assert_eq!(cur("0.4.1-android.2").to_string(), "0.4.1-android.2");
        for bad in [
            "v0.4.1+build",
            "v00.4.1",
            "v0.4.1 ",
            " v0.4.1",
            "V0.4.1",
            "vv0.4.1",
            "v0.4.1-android",
            "v0.4.1-android.",
            "v0.4.1-android.0",
            "v0.4.1-android.01",
            "v0.4.1-android.x",
            "v0.4.1-android.1.2",
            "v0.4.1-android.1+evil",
            "v0.4.1-beta.1",
            "v0.4-android.1",
            "Flowy_0.4.1_x64-setup.exe",
            "",
        ] {
            assert!(AndroidVersion::parse(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn ordering_is_by_core_then_n() {
        let plain = cur("0.4.1");
        let legacy = cur("0.4.1-android.1");
        assert_eq!(plain, legacy);
        assert_eq!(plain.cmp(&legacy), Ordering::Equal);
        assert_eq!(legacy.to_string(), "0.4.1-android.1");
        assert!(cur("0.4.1-android.2") > plain);
        assert!(cur("0.4.1-android.2") > legacy);
        assert!(cur("0.4.1-android.10") > cur("0.4.1-android.9"));
        assert!(cur("0.4.2-android.1") > cur("0.4.1-android.9"));
        assert!(cur("0.10.0-android.1") > cur("0.9.9-android.5"));
    }

    #[test]
    fn highest_android_release_wins_and_noise_is_ignored() {
        let releases = vec![
            release("v0.9.0", false, vec![]),
            {
                let mut r = full("v0.8.0");
                r.draft = true;
                r
            },
            full("v0.4.1-android.1"),
            full("v0.4.1-android.10"),
            full("v0.4.1-android.9"),
            // draft: never offered, even though it is the highest
            {
                let mut r = full("v0.5.0-android.1");
                r.draft = true;
                r
            },
            release("v0.4.2-androidx.1", false, vec![]),
            release("v0.4.2-android.01", false, vec![]),
            release("v0.4.2-android.1+evil", false, vec![]),
        ];
        let out = evaluate_android(&releases, &cur("0.4.1-android.1"), AndroidAbi::X86_64).unwrap();
        let AndroidCheck::Available(u) = out else {
            panic!("{out:?}")
        };
        assert_eq!(u.version, cur("0.4.1-android.10"));
        assert_eq!(u.apk.name, "flowy-0.4.1-android.10-x86_64.apk");
        assert_eq!(u.apk.sha256, Some([2; 32]));
        assert_eq!(u.sums.name, SUMS_ASSET_NAME);
        assert!(!u.notes.contains("evil"));
        assert!(u.html_url.is_some());
    }

    #[test]
    fn up_to_date_when_not_older() {
        let releases = vec![full("v0.4.1-android.1"), full("v0.4.1-android.2")];
        for current in ["0.4.1-android.2", "0.4.1-android.3", "0.5.0-android.1"] {
            let out = evaluate_android(&releases, &cur(current), AndroidAbi::Arm64V8a).unwrap();
            assert!(matches!(out, AndroidCheck::UpToDate { .. }), "{current}");
        }
        let none = evaluate_android(
            &[release("v1.0.0", false, vec![])],
            &cur("0.4.1-android.1"),
            AndroidAbi::Arm64V8a,
        )
        .unwrap();
        assert_eq!(none, AndroidCheck::UpToDate { latest: None });
    }

    #[test]
    fn equivalent_versions_never_offer_each_other() {
        for (current, tag) in [
            ("0.5.11", "v0.5.11-android.1"),
            ("0.5.11-android.1", "v0.5.11"),
        ] {
            let out = evaluate_android(&[full(tag)], &cur(current), AndroidAbi::Arm64V8a).unwrap();
            assert!(matches!(out, AndroidCheck::UpToDate { .. }));
        }
        let out = evaluate_android(
            &[full("v0.5.11-android.2")],
            &cur("0.5.11"),
            AndroidAbi::Arm64V8a,
        )
        .unwrap();
        assert!(matches!(out, AndroidCheck::Available(_)));
    }

    #[test]
    fn shared_release_wins_in_either_order_for_both_abis() {
        let plain = full("v0.5.11");
        let legacy = full("v0.5.11-android.1");
        for releases in [[plain.clone(), legacy.clone()], [legacy, plain]] {
            for (abi, want) in [
                (AndroidAbi::Arm64V8a, "flowy-0.5.11-arm64-v8a.apk"),
                (AndroidAbi::X86_64, "flowy-0.5.11-x86_64.apk"),
            ] {
                let out = evaluate_android(&releases, &cur("0.5.10-android.1"), abi).unwrap();
                let AndroidCheck::Available(u) = out else {
                    panic!("{out:?}")
                };
                assert_eq!(u.tag, "v0.5.11");
                assert_eq!(u.version.to_string(), "0.5.11");
                assert_eq!(u.apk.name, want);
            }
        }
    }

    #[test]
    fn shared_tags_without_the_device_apk_are_skipped() {
        let mut other_abi = full("v0.5.12");
        other_abi.assets.retain(|a| !a.name.ends_with("x86_64.apk"));
        let windows = release(
            "v0.5.13",
            false,
            vec![
                asset("Flowy_0.5.13_x64-setup.exe", None),
                asset(SUMS_ASSET_NAME, None),
            ],
        );
        let mut releases = vec![windows, other_abi];
        let current = cur("0.5.10");
        let check =
            |list: &[GithubRelease]| evaluate_android(list, &current, AndroidAbi::X86_64).unwrap();
        assert_eq!(check(&releases), AndroidCheck::UpToDate { latest: None });
        releases.push(full("v0.5.11"));
        assert!(matches!(check(&releases), AndroidCheck::Available(u) if u.tag == "v0.5.11"));
        releases[2].assets.retain(|a| a.name != SUMS_ASSET_NAME);
        assert_eq!(
            check(&releases),
            AndroidCheck::NotYetAvailable(cur("0.5.11"))
        );
    }

    #[test]
    fn asset_follows_the_abi() {
        let releases = vec![full("v0.4.1-android.2")];
        for (abi, want) in [
            (AndroidAbi::Arm64V8a, "flowy-0.4.1-android.2-arm64-v8a.apk"),
            (AndroidAbi::X86_64, "flowy-0.4.1-android.2-x86_64.apk"),
        ] {
            let AndroidCheck::Available(u) =
                evaluate_android(&releases, &cur("0.4.1-android.1"), abi).unwrap()
            else {
                panic!()
            };
            assert_eq!(u.apk.name, want);
        }
        assert_eq!(
            AndroidAbi::from_abi("arm64-v8a"),
            Some(AndroidAbi::Arm64V8a)
        );
        assert_eq!(AndroidAbi::from_abi("x86_64"), Some(AndroidAbi::X86_64));
        assert_eq!(AndroidAbi::from_abi("armeabi-v7a"), None);
        assert_eq!(AndroidAbi::from_abi("x86"), None);
    }

    #[test]
    fn missing_apk_or_sums_is_not_yet_available() {
        let v = cur("0.4.1-android.2");
        let no_sums = release(
            "v0.4.1-android.2",
            false,
            vec![asset(&v.apk_name(AndroidAbi::X86_64), Some([2; 32]))],
        );
        let no_abi = release(
            "v0.4.1-android.2",
            false,
            vec![
                asset(&v.apk_name(AndroidAbi::Arm64V8a), Some([1; 32])),
                asset(SUMS_ASSET_NAME, None),
            ],
        );
        for r in [no_sums, no_abi] {
            let out = evaluate_android(&[r], &cur("0.4.1-android.1"), AndroidAbi::X86_64).unwrap();
            assert_eq!(out, AndroidCheck::NotYetAvailable(v.clone()));
        }
        // An incomplete newest release does not hide a complete newer-than-current one.
        let mixed = vec![
            release("v0.4.1-android.3", false, vec![]),
            full("v0.4.1-android.2"),
        ];
        let out = evaluate_android(&mixed, &cur("0.4.1-android.1"), AndroidAbi::X86_64).unwrap();
        assert!(matches!(out, AndroidCheck::Available(u) if u.version == v));
    }

    #[test]
    fn shared_release_requires_both_urls_to_match_the_exact_tag() {
        for index in [0, 2] {
            let mut r = full("v0.5.11");
            let a = &mut r.assets[index];
            a.browser_download_url =
                format!("{RELEASE_DOWNLOAD_PREFIX}v0.5.11-android.1/{}", a.name);
            let out = evaluate_android(&[r], &cur("0.5.10"), AndroidAbi::Arm64V8a).unwrap();
            assert_eq!(out, AndroidCheck::NotYetAvailable(cur("0.5.11")));
        }
    }

    #[test]
    fn foreign_asset_urls_are_not_offered() {
        let mut r = full("v0.4.1-android.2");
        for a in &mut r.assets {
            a.browser_download_url = format!(
                "https://github.com/evil/repo/releases/download/v0.4.1-android.2/{}",
                a.name
            );
        }
        let out = evaluate_android(&[r], &cur("0.4.1-android.1"), AndroidAbi::X86_64).unwrap();
        assert_eq!(out, AndroidCheck::NotYetAvailable(cur("0.4.1-android.2")));
        let mut other_tag = full("v0.4.1-android.2");
        for a in &mut other_tag.assets {
            a.browser_download_url =
                format!("{RELEASE_DOWNLOAD_PREFIX}v0.4.0-android.9/{}", a.name);
        }
        let out =
            evaluate_android(&[other_tag], &cur("0.4.1-android.1"), AndroidAbi::X86_64).unwrap();
        assert!(matches!(out, AndroidCheck::NotYetAvailable(_)));
    }

    #[test]
    fn notes_lose_invisible_format_characters_but_keep_emoji_joiners() {
        let raw = "a\u{202E}b\u{200B}c\u{2066}d\u{FEFF}e👨\u{200D}👩";
        assert_eq!(strip_format_chars(raw), "abcde👨\u{200D}👩");
        // Tablonun eksik kalmış eski hâlinin kaçırdığı Cf karakterleri (L2).
        assert_eq!(
            strip_format_chars("a\u{890}b\u{891}c\u{110CD}d\u{13430}e\u{E0041}f"),
            "abcdef"
        );
        // Cf olmayan komşular kalır (U+2065 atanmamış, U+0888 Lm, U+2070 üst simge sıfır).
        assert_eq!(strip_format_chars("\u{2070}\u{0888}x"), "\u{2070}\u{0888}x");
    }

    #[test]
    fn rate_limit_and_transient_classification() {
        use reqwest::header::{HeaderMap, HeaderValue};
        let none = HeaderMap::new();
        assert!(rate_limit(StatusCode::TOO_MANY_REQUESTS, &none).is_some());
        assert!(rate_limit(StatusCode::FORBIDDEN, &none).is_none());
        let mut h = HeaderMap::new();
        h.insert("x-ratelimit-remaining", HeaderValue::from_static("0"));
        h.insert("x-ratelimit-reset", HeaderValue::from_static("1700000000"));
        assert!(matches!(
            rate_limit(StatusCode::FORBIDDEN, &h),
            Some(UpdateError::RateLimited {
                reset_unix: Some(1_700_000_000),
                ..
            })
        ));
        assert!(is_transient(&UpdateError::HttpStatus(503)));
        assert!(is_transient(&UpdateError::Network("x".into())));
        assert!(!is_transient(&UpdateError::HttpStatus(404)));
        assert!(!is_transient(&UpdateError::HashMismatch));
        assert!(!is_transient(&UpdateError::RateLimited {
            reset_unix: None,
            retry_after_secs: None
        }));
    }

    #[test]
    fn sums_parsing() {
        let h1 = [0xab; 32];
        let h2 = [0xcd; 32];
        let text = format!(
            "{} *flowy-a.apk\r\n{}  flowy-b.apk\n\nnot a line\n{} short\nzz{} bad.apk\n",
            hex(&h1),
            hex(&h2),
            "abcd",
            hex(&h1)
        );
        let got = parse_sha256sums(&text);
        assert_eq!(
            got,
            vec![
                ("flowy-a.apk".to_owned(), h1),
                ("flowy-b.apk".to_owned(), h2)
            ]
        );
    }

    fn rel_asset(name: &str, digest: Option<[u8; 32]>) -> ReleaseAsset {
        to_asset(&asset(name, digest)).unwrap()
    }

    #[test]
    fn shared_sums_include_windows_files() {
        let apk = rel_asset("flowy-0.5.11-arm64-v8a.apk", Some([1; 32]));
        let sums = format!(
            "{}  Flowy_0.5.11_x64-setup.exe\r\n{} *{}\r\n{}  Flowy_0.5.11_x64-setup.exe.sig\r\n",
            hex(&[2; 32]),
            hex(&[1; 32]),
            apk.name,
            hex(&[3; 32]),
        );
        assert_eq!(expected_hash(&sums, &apk).unwrap(), [1; 32]);
    }

    #[test]
    fn expected_hash_needs_both_sources_to_agree() {
        let h = [7u8; 32];
        let other = [8u8; 32];
        let line = |h: &[u8; 32]| format!("{} *flowy-x.apk\n", hex(h));
        // Both agree.
        assert_eq!(
            expected_hash(&line(&h), &rel_asset("flowy-x.apk", Some(h))).unwrap(),
            h
        );
        // GitHub digest differs from SHA256SUMS.
        assert!(matches!(
            expected_hash(&line(&other), &rel_asset("flowy-x.apk", Some(h))),
            Err(UpdateError::HashMismatch)
        ));
        // Digest missing.
        assert!(matches!(
            expected_hash(&line(&h), &rel_asset("flowy-x.apk", None)),
            Err(UpdateError::InvalidMetadata(_))
        ));
        // No line for this asset (other asset's line must not count).
        assert!(matches!(
            expected_hash(&line(&h), &rel_asset("flowy-y.apk", Some(h))),
            Err(UpdateError::InvalidMetadata(_))
        ));
        assert!(matches!(
            expected_hash("", &rel_asset("flowy-x.apk", Some(h))),
            Err(UpdateError::InvalidMetadata(_))
        ));
        // Duplicate conflicting lines.
        let dup = format!("{}{}", line(&h), line(&other));
        assert!(matches!(
            expected_hash(&dup, &rel_asset("flowy-x.apk", Some(h))),
            Err(UpdateError::HashMismatch)
        ));
    }

    // --- local server: download, resume, refusal ---

    struct Local {
        server: Arc<Server>,
        base: String,
    }
    impl Drop for Local {
        fn drop(&mut self) {
            self.server.unblock();
        }
    }

    fn serve(apk: Vec<u8>, sums: String) -> Local {
        let server = Arc::new(Server::http("127.0.0.1:0").unwrap());
        let port = server.server_addr().to_ip().unwrap().port();
        let s = server.clone();
        thread::spawn(move || {
            for req in s.incoming_requests() {
                let url = req.url().to_owned();
                if url.ends_with("SHA256SUMS.txt") {
                    let _ = req.respond(Response::from_string(sums.clone()));
                } else {
                    let range = req
                        .headers()
                        .iter()
                        .find(|h| h.field.equiv("Range"))
                        .map(|h| h.value.as_str().to_owned());
                    if let Some(r) = range {
                        let start: usize = r
                            .trim_start_matches("bytes=")
                            .trim_end_matches('-')
                            .parse()
                            .unwrap();
                        let body = apk[start..].to_vec();
                        let cr = format!("bytes {start}-{}/{}", apk.len() - 1, apk.len());
                        let resp = Response::from_data(body)
                            .with_status_code(206)
                            .with_header(Header::from_bytes("Content-Range", cr).unwrap());
                        let _ = req.respond(resp);
                    } else {
                        let _ = req.respond(Response::from_data(apk.clone()));
                    }
                }
            }
        });
        Local {
            server,
            base: format!("http://127.0.0.1:{port}"),
        }
    }

    fn local_update(base: &str, apk: &[u8], digest: [u8; 32]) -> (AndroidUpdate, AndroidUpdater) {
        let ep = Endpoints {
            api_url: String::new(),
            allowed_hosts: vec!["127.0.0.1".to_owned()],
            require_https: false,
        };
        let name = "flowy-0.4.1-android.2-x86_64.apk";
        let upd = AndroidUpdate {
            version: cur("0.4.1-android.2"),
            tag: "v0.4.1-android.2".to_owned(),
            notes: String::new(),
            html_url: None,
            apk: ReleaseAsset {
                name: name.to_owned(),
                url: format!("{base}/{name}"),
                size: apk.len() as u64,
                sha256: Some(digest),
            },
            sums: ReleaseAsset {
                name: SUMS_ASSET_NAME.to_owned(),
                url: format!("{base}/SHA256SUMS.txt"),
                size: 10,
                sha256: None,
            },
        };
        (
            upd,
            AndroidUpdater::with_endpoints(ep, String::new()).unwrap(),
        )
    }

    fn sha(data: &[u8]) -> [u8; 32] {
        Sha256::digest(data).into()
    }

    fn payload() -> Vec<u8> {
        (0..300_000u32).map(|i| (i % 251) as u8).collect()
    }

    #[test]
    fn download_verifies_and_resumes() {
        let apk = payload();
        let h = sha(&apk);
        let srv = serve(
            apk.clone(),
            format!("{} *flowy-0.4.1-android.2-x86_64.apk\n", hex(&h)),
        );
        let (upd, up) = local_update(&srv.base, &apk, h);
        let dir = tempfile::tempdir().unwrap();
        // A partial file from an earlier attempt is resumed, not restarted.
        let part = dir.path().join(format!("{}.part", upd.apk.name));
        fs::write(&part, &apk[..100_000]).unwrap();
        let mut first = None;
        let path = up
            .download_verified(&upd, dir.path(), &CancelToken::new(), &mut |d, _| {
                first.get_or_insert(d);
            })
            .unwrap();
        assert!(first.is_some_and(|d| d > 100_000 && d <= 100_000 + CHUNK as u64));
        assert_eq!(fs::read(&path).unwrap(), apk);
        assert!(!part.exists());
    }

    /// Raw TCP server for interrupted transfers: while `healthy` is false it sends only the first
    /// `cut` bytes of a full response and drops the connection; once healthy it honours `Range`.
    fn serve_flaky(
        apk: Vec<u8>,
        sums: String,
        cut: usize,
        healthy: Arc<std::sync::atomic::AtomicBool>,
        ranges: Arc<Mutex<Vec<u64>>>,
    ) -> String {
        use std::io::{BufRead, BufReader};
        use std::net::TcpListener;
        use std::sync::atomic::Ordering;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut first = String::new();
                reader.read_line(&mut first).unwrap();
                let mut range = None;
                loop {
                    let mut l = String::new();
                    if reader.read_line(&mut l).unwrap() == 0 || l == "\r\n" {
                        break;
                    }
                    if let Some(v) = l.to_ascii_lowercase().strip_prefix("range: bytes=") {
                        range = v.trim().trim_end_matches('-').parse::<usize>().ok();
                    }
                }
                if first.contains("SHA256SUMS.txt") {
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sums}",
                        sums.len()
                    );
                } else if let Some(start) = range.filter(|_| healthy.load(Ordering::SeqCst)) {
                    ranges.lock().unwrap().push(start as u64);
                    let body = &apk[start..];
                    let _ = write!(
                        stream,
                        "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {start}-{}/{}\r\nConnection: close\r\n\r\n",
                        body.len(),
                        apk.len() - 1,
                        apk.len()
                    );
                    let _ = stream.write_all(body);
                } else {
                    // Full response header, but the body stops early (network dropped).
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        apk.len()
                    );
                    let _ = stream.write_all(&apk[..cut]);
                }
            }
        });
        format!("http://127.0.0.1:{port}")
    }

    #[test]
    fn interrupted_download_keeps_the_partial_file_and_resumes_with_range() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let apk = payload();
        let h = sha(&apk);
        let healthy = Arc::new(AtomicBool::new(false));
        let ranges = Arc::new(Mutex::new(Vec::new()));
        let base = serve_flaky(
            apk.clone(),
            format!("{} *flowy-0.4.1-android.2-x86_64.apk\n", hex(&h)),
            120_000,
            healthy.clone(),
            ranges.clone(),
        );
        let (upd, up) = local_update(&base, &apk, h);
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join(format!("{}.part", upd.apk.name));

        // Network keeps failing: the call errors out but the partial bytes stay on disk.
        let err = up
            .download_verified(&upd, dir.path(), &CancelToken::new(), &mut |_, _| {})
            .unwrap_err();
        assert!(matches!(err, UpdateError::Network(_)), "{err:?}");
        let kept = fs::metadata(&part).unwrap().len();
        assert!(kept > 0 && kept < apk.len() as u64, "kept {kept}");

        // Back online: the next call asks only for the rest and verifies the whole file.
        healthy.store(true, Ordering::SeqCst);
        let path = up
            .download_verified(&upd, dir.path(), &CancelToken::new(), &mut |_, _| {})
            .unwrap();
        assert_eq!(ranges.lock().unwrap().as_slice(), &[kept]);
        assert_eq!(fs::read(&path).unwrap(), apk);
        assert!(!part.exists());
    }

    #[test]
    fn download_refuses_wrong_hash_and_deletes_file() {
        let apk = payload();
        let h = sha(&apk);
        let wrong = [9u8; 32];
        // SHA256SUMS disagrees with the digest: refused before any APK byte is fetched.
        let srv = serve(
            apk.clone(),
            format!("{} *flowy-0.4.1-android.2-x86_64.apk\n", hex(&wrong)),
        );
        let (upd, up) = local_update(&srv.base, &apk, h);
        let dir = tempfile::tempdir().unwrap();
        let err = up
            .download_verified(&upd, dir.path(), &CancelToken::new(), &mut |_, _| {})
            .unwrap_err();
        assert!(matches!(err, UpdateError::HashMismatch));
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);

        // Both sources agree but the bytes served are different: refused, file removed.
        let mut tampered = apk.clone();
        tampered[10] ^= 1;
        let srv = serve(
            tampered,
            format!("{} *flowy-0.4.1-android.2-x86_64.apk\n", hex(&h)),
        );
        let (upd, up) = local_update(&srv.base, &apk, h);
        let err = up
            .download_verified(&upd, dir.path(), &CancelToken::new(), &mut |_, _| {})
            .unwrap_err();
        assert!(matches!(err, UpdateError::HashMismatch));
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);

        // SHA256SUMS lacks the line: refused.
        let srv = serve(apk.clone(), String::new());
        let (upd, up) = local_update(&srv.base, &apk, h);
        let err = up
            .download_verified(&upd, dir.path(), &CancelToken::new(), &mut |_, _| {})
            .unwrap_err();
        assert!(matches!(err, UpdateError::InvalidMetadata(_)));
    }

    #[test]
    fn oversized_asset_is_refused_without_network() {
        let (mut upd, up) = local_update("http://127.0.0.1:9", &[1], [0; 32]);
        upd.apk.size = MAX_APK_BYTES + 1;
        let dir = tempfile::tempdir().unwrap();
        let err = up
            .download_verified(&upd, dir.path(), &CancelToken::new(), &mut |_, _| {})
            .unwrap_err();
        assert!(matches!(err, UpdateError::TooLarge { .. }));
    }

    #[test]
    fn production_client_only_talks_to_github_over_https() {
        let ep = Endpoints::github();
        assert!(ep.parse_checked(RELEASES_API).is_ok());
        assert!(
            ep.parse_checked("http://github.com/alperensu/flowy")
                .is_err()
        );
        assert!(ep.parse_checked("https://evil.example/a.apk").is_err());
    }
}
