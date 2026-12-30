//! Headphone correction profile index from OPRA (`https://opra.roonlabs.net/database_v1.jsonl`),
//! filtered to `oratory1990` parametric EQ profiles.
//!
//! Nothing is embedded in the binary and nothing is fetched automatically: the index is built
//! once on demand when the user asks, stored compactly beside the other cached data, and
//! refreshed conditionally (ETag / Last-Modified) once it is at least 30 days old. When a
//! refresh fails, the previous cached index remains intact.

use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use reqwest::StatusCode;
use reqwest::Url;
use reqwest::blocking::Client;
use reqwest::header::{CONTENT_ENCODING, ETAG, IF_MODIFIED_SINCE, IF_NONE_MATCH, LAST_MODIFIED};
use serde::{Deserialize, Serialize};

use crate::Clock;
use crate::search_fold::fold_search;
use crate::text::safe_text;

/// Official OPRA JSONL database endpoint.
pub const OPRA_URL: &str = "https://opra.roonlabs.net/database_v1.jsonl";
/// The only host the default fetcher is allowed to contact or be redirected to.
pub const OPRA_HOST: &str = "opra.roonlabs.net";
/// Author filter: only `oratory1990` headphone profiles are indexed.
pub const OPRA_AUTHOR: &str = "oratory1990";
/// Maximum unpacked response / stream size accepted (32 MiB).
pub const OPRA_MAX_UNPACKED_BYTES: u64 = 32 * 1024 * 1024;
/// Minimum age before a conditional refresh hits the network (30 days).
pub const OPRA_REFRESH_INTERVAL_SECS: i64 = 30 * 24 * 3600;
const CLOCK_SKEW_TOLERANCE_SECS: i64 = 5 * 60;
const INCOMPLETE_INDEX_TIMESTAMP: i64 = i64::MIN;
/// Whole-request timeout for the OPRA database (about 12.6 MB, so slow lines need room).
pub const OPRA_TIMEOUT: Duration = Duration::from_secs(180);
/// Connect timeout for downloading the OPRA database.
pub const OPRA_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Maximum number of parametric bands accepted in one profile.
pub const OPRA_MAX_BANDS: usize = 20;
/// Default compact index filename stored beside the other cached data.
pub const OPRA_INDEX_FILE: &str = "opra_oratory1990_v1.json";
/// On-disk index schema version.
pub const OPRA_INDEX_VERSION: u32 = 1;

const MAX_LINE_BYTES: usize = 64 * 1024;
const MAX_LINES: usize = 200_000;
const MAX_VENDORS: usize = 20_000;
const MAX_PRODUCTS: usize = 100_000;
const MAX_EQS: usize = 20_000;
const MAX_INDEX_FILE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_REDIRECTS: usize = 3;

const MAX_ID_CHARS: usize = 160;
const MAX_VENDOR_CHARS: usize = 120;
const MAX_PRODUCT_CHARS: usize = 160;
const MAX_DETAILS_CHARS: usize = 200;
const MAX_AUTHOR_CHARS: usize = 80;
const MAX_LINK_CHARS: usize = 512;

const PREAMP_MIN_DB: f32 = -30.0;
const PREAMP_MAX_DB: f32 = 12.0;
const GAIN_MIN_DB: f32 = -30.0;
const GAIN_MAX_DB: f32 = 30.0;
const FREQ_MIN_HZ: f32 = 10.0;
const FREQ_MAX_HZ: f32 = 24_000.0;
const Q_MIN: f32 = 0.1;
const Q_MAX: f32 = 30.0;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Supported parametric filter shapes from OPRA.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpraFilterKind {
    Peaking,
    LowShelf,
    HighShelf,
}

/// One parametric filter band stored compactly in the cached index.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct OpraBand {
    #[serde(rename = "t")]
    pub kind: OpraFilterKind,
    #[serde(rename = "f")]
    pub frequency_hz: f32,
    #[serde(rename = "g")]
    pub gain_db: f32,
    #[serde(rename = "q")]
    pub q: f32,
}

impl OpraBand {
    pub fn is_valid(&self) -> bool {
        self.frequency_hz.is_finite()
            && (FREQ_MIN_HZ..=FREQ_MAX_HZ).contains(&self.frequency_hz)
            && self.gain_db.is_finite()
            && (GAIN_MIN_DB..=GAIN_MAX_DB).contains(&self.gain_db)
            && self.q.is_finite()
            && (Q_MIN..=Q_MAX).contains(&self.q)
    }
}

/// One indexed headphone EQ profile (all variants of a product are kept, distinguished by
/// `details`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpraProfile {
    pub id: String,
    pub vendor: String,
    pub product: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub details: String,
    pub author: String,
    /// Display-only attribution URL (`https://` only; never fetched).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    pub preamp_db: f32,
    pub bands: Vec<OpraBand>,
}

impl OpraProfile {
    /// Human-readable label combining vendor, product and optional variant details.
    pub fn display_name(&self) -> String {
        let base = if self.vendor.is_empty() {
            self.product.clone()
        } else {
            format!("{} {}", self.vendor, self.product)
        };
        if self.details.is_empty() {
            base
        } else {
            format!("{base} ({})", self.details)
        }
    }

    fn sanitized(self) -> Option<OpraProfile> {
        let id = clean_field(&self.id, MAX_ID_CHARS);
        let vendor = clean_field(&self.vendor, MAX_VENDOR_CHARS);
        let product = clean_field(&self.product, MAX_PRODUCT_CHARS);
        let author = clean_field(&self.author, MAX_AUTHOR_CHARS);
        if id.is_empty() || vendor.is_empty() || product.is_empty() || author != OPRA_AUTHOR {
            return None;
        }
        if !self.preamp_db.is_finite()
            || !(PREAMP_MIN_DB..=PREAMP_MAX_DB).contains(&self.preamp_db)
            || self.bands.is_empty()
            || self.bands.len() > OPRA_MAX_BANDS
            || !self.bands.iter().all(OpraBand::is_valid)
        {
            return None;
        }
        Some(OpraProfile {
            id,
            vendor,
            product,
            details: clean_field(&self.details, MAX_DETAILS_CHARS),
            author,
            link: clean_https_link(self.link.as_deref()),
            preamp_db: self.preamp_db,
            bands: self.bands,
        })
    }
}

/// Compact local index built once from OPRA and stored beside other cached data.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpraIndex {
    pub version: u32,
    /// Unix timestamp (seconds) of the last successful fetch or 304 confirmation.
    pub fetched_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_modified: Option<String>,
    pub profiles: Vec<OpraProfile>,
}

/// Default index file path inside a Flowy cache/data directory.
pub fn opra_index_path(cache_dir: &Path) -> PathBuf {
    cache_dir.join(OPRA_INDEX_FILE)
}

impl OpraIndex {
    /// Incomplete indexes and timestamps beyond the clock skew tolerance need a refresh too.
    pub fn is_stale(&self, now_unix: i64) -> bool {
        let age = now_unix.saturating_sub(self.fetched_at);
        self.profiles.is_empty()
            || self.fetched_at == INCOMPLETE_INDEX_TIMESTAMP
            || !(-CLOCK_SKEW_TOLERANCE_SECS..OPRA_REFRESH_INTERVAL_SECS).contains(&age)
    }

    /// Reads the cached index from `path`. Returns `Ok(None)` when the file does not exist.
    pub fn load(path: &Path) -> anyhow::Result<Option<OpraIndex>> {
        let meta = match std::fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).context("kulaklık dizini okunamadı"),
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            bail!("kulaklık dizini dosyası geçersiz");
        }
        let mut bytes = Vec::new();
        File::open(path)
            .context("kulaklık dizini açılamadı")?
            .take(MAX_INDEX_FILE_BYTES + 1)
            .read_to_end(&mut bytes)
            .context("kulaklık dizini okunamadı")?;
        if bytes.len() as u64 > MAX_INDEX_FILE_BYTES {
            bail!("kulaklık dizini çok büyük");
        }
        let mut idx: OpraIndex = serde_json::from_slice(&bytes).context("kulaklık dizini bozuk")?;
        if idx.version != OPRA_INDEX_VERSION {
            bail!("desteklenmeyen kulaklık dizini sürümü: {}", idx.version);
        }
        idx.etag = clean_header_value(idx.etag.as_deref(), 256);
        idx.last_modified = clean_header_value(idx.last_modified.as_deref(), 128);
        let original_count = idx.profiles.len();
        idx.profiles = idx
            .profiles
            .into_iter()
            .take(MAX_EQS)
            .filter_map(OpraProfile::sanitized)
            .collect();
        if idx.profiles.is_empty() || idx.profiles.len() != original_count {
            // Keep usable profiles offline, but require a full download on the next refresh.
            idx.fetched_at = INCOMPLETE_INDEX_TIMESTAMP;
            idx.etag = None;
            idx.last_modified = None;
        }
        Ok(Some(idx))
    }

    /// Atomically writes the compact index to `path` (temp file + sync + rename).
    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        let bytes = serde_json::to_vec(self).context("kulaklık dizini serileştirilemedi")?;
        if bytes.len() as u64 > MAX_INDEX_FILE_BYTES {
            bail!("kulaklık dizini çok büyük");
        }
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or_else(|| anyhow!("kulaklık dizini klasörü yok"))?;
        std::fs::create_dir_all(parent).context("kulaklık dizini klasörü oluşturulamadı")?;
        if let Ok(meta) = std::fs::symlink_metadata(path)
            && meta.file_type().is_symlink()
        {
            bail!("kulaklık dizini yolu sembolik bağ olamaz");
        }
        let unique = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_extension(format!("tmp{}-{unique}", std::process::id()));
        let write_res = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .and_then(|mut f| {
                f.write_all(&bytes)?;
                f.sync_all()
            })
            .and_then(|_| std::fs::rename(&tmp, path));
        if let Err(e) = write_res {
            let _ = std::fs::remove_file(&tmp);
            return Err(e).context("kulaklık dizini yazılamadı");
        }
        Ok(())
    }

    /// Searches indexed profiles by name (vendor, product, details), tolerant to case,
    /// spaces, hyphens and Turkish letters, returning the most exact matches first.
    pub fn search(&self, query: &str, limit: usize) -> Vec<&OpraProfile> {
        if limit == 0 {
            return Vec::new();
        }
        let q_spaced = fold_search(query);
        let q_compact = compact(&q_spaced);
        if q_compact.is_empty() {
            return Vec::new();
        }
        let q_tokens: Vec<&str> = q_spaced.split(' ').filter(|w| !w.is_empty()).collect();
        let mut ranked: Vec<((u8, usize, usize), &OpraProfile)> = self
            .profiles
            .iter()
            .filter_map(|p| {
                score_profile(&q_spaced, &q_compact, &q_tokens, p).map(|score| (score, p))
            })
            .collect();
        ranked.sort_by(|(sa, pa), (sb, pb)| {
            sa.cmp(sb)
                .then_with(|| pa.vendor.to_lowercase().cmp(&pb.vendor.to_lowercase()))
                .then_with(|| pa.product.to_lowercase().cmp(&pb.product.to_lowercase()))
                .then_with(|| pa.details.to_lowercase().cmp(&pb.details.to_lowercase()))
                .then_with(|| pa.id.cmp(&pb.id))
        });
        ranked.truncate(limit);
        ranked.into_iter().map(|(_, p)| p).collect()
    }
}

fn compact(s: &str) -> String {
    s.chars().filter(|&c| c != ' ').collect()
}

fn starts_with_word(haystack: &str, prefix: &str) -> bool {
    haystack.starts_with(prefix)
        && haystack
            .as_bytes()
            .get(prefix.len())
            .is_some_and(|&b| b == b' ')
}

fn match_all_tokens(tokens: &[&str], spaced: &str, joined: &str) -> Option<usize> {
    let words: Vec<&str> = spaced.split(' ').filter(|w| !w.is_empty()).collect();
    let mut cost = 0usize;
    for &tok in tokens {
        if words.contains(&tok) {
            // Exact word match: cost 0.
        } else if words.iter().any(|w| w.starts_with(tok)) {
            cost += 1;
        } else if joined.contains(tok) {
            cost += 2;
        } else {
            return None;
        }
    }
    Some(cost)
}

/// Lower score tuple means a more exact match.
fn score_profile(
    q_spaced: &str,
    q_compact: &str,
    q_tokens: &[&str],
    p: &OpraProfile,
) -> Option<(u8, usize, usize)> {
    let vendor = fold_search(&p.vendor);
    let product = fold_search(&p.product);
    let full = if vendor.is_empty() {
        product.clone()
    } else if product.is_empty() {
        vendor.clone()
    } else {
        format!("{vendor} {product}")
    };
    let details = fold_search(&p.details);
    let vendor_c = compact(&vendor);
    let product_c = compact(&product);
    let full_c = compact(&full);
    let all_spaced = if details.is_empty() {
        full.clone()
    } else {
        format!("{full} {details}")
    };
    let all_c = compact(&all_spaced);

    // Tier 0: exact full name or exact product name (spaced or space/hyphen-collapsed).
    if full == q_spaced {
        return Some((0, 0, full_c.len()));
    }
    if product == q_spaced {
        return Some((0, 1, full_c.len()));
    }
    if full_c == q_compact {
        return Some((0, 2, full_c.len()));
    }
    if product_c == q_compact {
        return Some((0, 3, full_c.len()));
    }

    // Tier 1: prefix match on full name or product name.
    if starts_with_word(&full, q_spaced) {
        return Some((1, 0, full_c.len()));
    }
    if starts_with_word(&product, q_spaced) {
        return Some((1, 1, full_c.len()));
    }
    if full_c.starts_with(q_compact) {
        return Some((1, 2, full_c.len()));
    }
    if product_c.starts_with(q_compact) {
        return Some((1, 3, full_c.len()));
    }

    // Tier 2: exact or prefix match on vendor name.
    if vendor == q_spaced || vendor_c == q_compact {
        return Some((2, 0, full_c.len()));
    }
    if starts_with_word(&vendor, q_spaced) || vendor_c.starts_with(q_compact) {
        return Some((2, 1, full_c.len()));
    }

    // Tier 3: every typed token matches inside vendor + product.
    if let Some(cost) = match_all_tokens(q_tokens, &full, &full_c) {
        return Some((3, cost, full_c.len()));
    }

    // Tier 4: every typed token matches inside vendor + product + details.
    if !details.is_empty()
        && let Some(cost) = match_all_tokens(q_tokens, &all_spaced, &all_c)
    {
        return Some((4, cost, all_c.len()));
    }

    // Tier 5: compact substring match (e.g. "xm5" -> "WH-1000XM5", "650" -> "HD 650").
    if product_c.contains(q_compact) {
        return Some((5, 0, full_c.len()));
    }
    if full_c.contains(q_compact) {
        return Some((5, 1, full_c.len()));
    }
    if all_c.contains(q_compact) {
        return Some((5, 2, all_c.len()));
    }
    None
}

// ---- OPRA JSONL streaming parser -----------------------------------------------------------

fn clean_field(s: &str, max: usize) -> String {
    safe_text(s, max.saturating_mul(2))
        .trim()
        .chars()
        .take(max)
        .collect::<String>()
        .trim()
        .to_string()
}

fn clean_https_link(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_LINK_CHARS || trimmed.chars().any(char::is_control)
    {
        return None;
    }
    let parsed = Url::parse(trimmed).ok()?;
    if parsed.scheme() != "https"
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return None;
    }
    Some(trimmed.to_string())
}

fn clean_header_value(raw: Option<&str>, max: usize) -> Option<String> {
    let s = raw?.trim();
    if s.is_empty() || s.len() > max || s.bytes().any(|b| b < 0x20 || b == 0x7F) {
        return None;
    }
    Some(s.to_string())
}

#[derive(Deserialize)]
struct LineHeader {
    #[serde(rename = "type")]
    record_type: String,
}

#[derive(Deserialize)]
struct RawVendorLine {
    id: String,
    data: RawVendorData,
}

#[derive(Deserialize)]
struct RawVendorData {
    name: String,
}

#[derive(Deserialize)]
struct RawProductLine {
    id: String,
    data: RawProductData,
}

#[derive(Deserialize)]
struct RawProductData {
    name: String,
    vendor_id: String,
}

#[derive(Deserialize)]
struct RawEqLine {
    id: String,
    product_id: String,
    data: RawEqData,
}

#[derive(Deserialize)]
struct RawEqData {
    author: String,
    #[serde(default)]
    details: Option<String>,
    #[serde(default)]
    link: Option<String>,
    #[serde(rename = "type", default)]
    eq_type: Option<String>,
    parameters: RawEqParameters,
}

#[derive(Deserialize)]
struct RawEqParameters {
    #[serde(default)]
    gain_db: Option<f64>,
    #[serde(default)]
    bands: Vec<RawOpraBand>,
}

#[derive(Deserialize)]
struct RawOpraBand {
    #[serde(rename = "type")]
    band_type: String,
    #[serde(default)]
    frequency: Option<f64>,
    #[serde(default)]
    gain_db: Option<f64>,
    #[serde(default)]
    q: Option<f64>,
}

struct ParsedProduct {
    name: String,
    vendor_id: String,
}

struct ParsedEq {
    id: String,
    product_id: String,
    details: String,
    link: Option<String>,
    preamp_db: f32,
    bands: Vec<OpraBand>,
}

enum LineRead {
    Line,
    TooLong,
    Eof,
}

/// Reads one newline-delimited record into `buf` without ever allocating beyond
/// [`MAX_LINE_BYTES`], while enforcing `max_total` across the entire stream.
fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    total: &mut u64,
    max_total: u64,
) -> anyhow::Result<LineRead> {
    buf.clear();
    let mut too_long = false;
    let mut got_any = false;
    loop {
        let avail = reader.fill_buf().context("OPRA akışı okunamadı")?;
        if avail.is_empty() {
            if !got_any {
                return Ok(LineRead::Eof);
            }
            return Ok(if too_long {
                LineRead::TooLong
            } else {
                LineRead::Line
            });
        }
        got_any = true;
        let (take, found_nl) = match avail.iter().position(|&b| b == b'\n') {
            Some(pos) => (pos + 1, true),
            None => (avail.len(), false),
        };
        *total = total.saturating_add(take as u64);
        if *total > max_total {
            bail!("OPRA verisi boyut sınırını aştı ({max_total} bayt)");
        }
        if !too_long {
            if buf.len() + take <= MAX_LINE_BYTES {
                buf.extend_from_slice(&avail[..take]);
            } else {
                buf.clear();
                too_long = true;
            }
        }
        reader.consume(take);
        if found_nl {
            return Ok(if too_long {
                LineRead::TooLong
            } else {
                LineRead::Line
            });
        }
    }
}

fn parse_opra_band(raw: RawOpraBand) -> Option<OpraBand> {
    let kind = match raw.band_type.as_str() {
        "peak_dip" => OpraFilterKind::Peaking,
        "low_shelf" => OpraFilterKind::LowShelf,
        "high_shelf" => OpraFilterKind::HighShelf,
        // Any other filter type (such as `low_pass`) makes the whole profile unusable.
        _ => return None,
    };
    let freq = raw.frequency?;
    let gain = raw.gain_db?;
    let q = raw.q?;
    if !freq.is_finite() || !gain.is_finite() || !q.is_finite() {
        return None;
    }
    let band = OpraBand {
        kind,
        frequency_hz: freq as f32,
        gain_db: gain as f32,
        q: q as f32,
    };
    band.is_valid().then_some(band)
}

/// Streams an OPRA JSONL file line by line (capped at [`OPRA_MAX_UNPACKED_BYTES`]), keeping
/// only valid `oratory1990` parametric EQ profiles whose bands are all supported.
///
/// Records may arrive in any order (an `eq` line may appear before its `product` and `vendor`).
/// Unknown record types and broken or overlong lines are skipped.
pub fn parse_opra_jsonl<R: BufRead>(reader: R) -> anyhow::Result<Vec<OpraProfile>> {
    parse_opra_jsonl_buf_capped(reader, OPRA_MAX_UNPACKED_BYTES)
}

/// Like [`parse_opra_jsonl`], accepting any [`Read`] and an explicit unpacked byte cap.
pub fn parse_opra_jsonl_capped<R: Read>(
    reader: R,
    max_bytes: u64,
) -> anyhow::Result<Vec<OpraProfile>> {
    parse_opra_jsonl_buf_capped(BufReader::new(reader), max_bytes)
}

fn parse_opra_jsonl_buf_capped<R: BufRead>(
    mut reader: R,
    max_bytes: u64,
) -> anyhow::Result<Vec<OpraProfile>> {
    let mut vendors: HashMap<String, String> = HashMap::new();
    let mut products: HashMap<String, ParsedProduct> = HashMap::new();
    let mut eqs: Vec<ParsedEq> = Vec::new();
    let mut seen_eq_ids: HashSet<String> = HashSet::new();

    let mut buf = Vec::with_capacity(4096);
    let mut total_bytes = 0u64;
    let mut line_count = 0usize;

    loop {
        match read_bounded_line(&mut reader, &mut buf, &mut total_bytes, max_bytes)? {
            LineRead::Eof => break,
            LineRead::TooLong => {
                line_count += 1;
                if line_count > MAX_LINES {
                    bail!("OPRA satır sınırı aşıldı ({MAX_LINES})");
                }
                continue;
            }
            LineRead::Line => {}
        }
        line_count += 1;
        if line_count > MAX_LINES {
            bail!("OPRA satır sınırı aşıldı ({MAX_LINES})");
        }
        let raw_slice = if line_count == 1 {
            buf.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&buf)
        } else {
            &buf
        };
        let Ok(line) = std::str::from_utf8(raw_slice) else {
            continue;
        };
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(header) = serde_json::from_str::<LineHeader>(line) else {
            continue;
        };
        match header.record_type.as_str() {
            "vendor" => {
                if vendors.len() >= MAX_VENDORS {
                    continue;
                }
                let Ok(v) = serde_json::from_str::<RawVendorLine>(line) else {
                    continue;
                };
                let id = clean_field(&v.id, MAX_ID_CHARS);
                let name = clean_field(&v.data.name, MAX_VENDOR_CHARS);
                if !id.is_empty() && !name.is_empty() {
                    vendors.entry(id).or_insert(name);
                }
            }
            "product" => {
                if products.len() >= MAX_PRODUCTS {
                    continue;
                }
                let Ok(p) = serde_json::from_str::<RawProductLine>(line) else {
                    continue;
                };
                let id = clean_field(&p.id, MAX_ID_CHARS);
                let name = clean_field(&p.data.name, MAX_PRODUCT_CHARS);
                let vendor_id = clean_field(&p.data.vendor_id, MAX_ID_CHARS);
                if !id.is_empty() && !name.is_empty() && !vendor_id.is_empty() {
                    products
                        .entry(id)
                        .or_insert(ParsedProduct { name, vendor_id });
                }
            }
            "eq" => {
                if eqs.len() >= MAX_EQS {
                    continue;
                }
                let Ok(eq) = serde_json::from_str::<RawEqLine>(line) else {
                    continue;
                };
                if clean_field(&eq.data.author, MAX_AUTHOR_CHARS) != OPRA_AUTHOR {
                    continue;
                }
                if eq.data.eq_type.as_deref() != Some("parametric_eq") {
                    continue;
                }
                let id = clean_field(&eq.id, MAX_ID_CHARS);
                let product_id = clean_field(&eq.product_id, MAX_ID_CHARS);
                if id.is_empty() || product_id.is_empty() || seen_eq_ids.contains(&id) {
                    continue;
                }
                let preamp = eq.data.parameters.gain_db.unwrap_or(0.0);
                if !preamp.is_finite() {
                    continue;
                }
                let preamp_db = preamp as f32;
                if !(PREAMP_MIN_DB..=PREAMP_MAX_DB).contains(&preamp_db) {
                    continue;
                }
                let raw_bands = eq.data.parameters.bands;
                if raw_bands.is_empty() || raw_bands.len() > OPRA_MAX_BANDS {
                    continue;
                }
                let Some(bands) = raw_bands
                    .into_iter()
                    .map(parse_opra_band)
                    .collect::<Option<Vec<_>>>()
                else {
                    continue;
                };
                let details = eq
                    .data
                    .details
                    .as_deref()
                    .map(|d| clean_field(d, MAX_DETAILS_CHARS))
                    .unwrap_or_default();
                let link = clean_https_link(eq.data.link.as_deref());
                seen_eq_ids.insert(id.clone());
                eqs.push(ParsedEq {
                    id,
                    product_id,
                    details,
                    link,
                    preamp_db,
                    bands,
                });
            }
            _ => {}
        }
    }

    let mut profiles: Vec<OpraProfile> = eqs
        .into_iter()
        .filter_map(|eq| {
            let product = products.get(&eq.product_id)?;
            let vendor = vendors.get(&product.vendor_id)?;
            Some(OpraProfile {
                id: eq.id,
                vendor: vendor.clone(),
                product: product.name.clone(),
                details: eq.details,
                author: OPRA_AUTHOR.to_string(),
                link: eq.link,
                preamp_db: eq.preamp_db,
                bands: eq.bands,
            })
        })
        .collect();
    profiles.sort_by(|a, b| {
        a.vendor
            .to_lowercase()
            .cmp(&b.vendor.to_lowercase())
            .then_with(|| a.product.to_lowercase().cmp(&b.product.to_lowercase()))
            .then_with(|| a.details.to_lowercase().cmp(&b.details.to_lowercase()))
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(profiles)
}

// ---- Fetcher & conditional 30-day cache ----------------------------------------------------

/// Conditional request validators carried from the previously cached index.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FetchCondition {
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}

/// Answer from [`OpraFetcher::fetch`].
#[derive(Debug, Clone, PartialEq)]
pub enum FetchOutcome {
    /// Server answered `304 Not Modified`: keep the cached profiles and renew `fetched_at`.
    NotModified {
        etag: Option<String>,
        last_modified: Option<String>,
    },
    /// Fresh OPRA database downloaded and parsed into profiles.
    Updated {
        profiles: Vec<OpraProfile>,
        etag: Option<String>,
        last_modified: Option<String>,
    },
}

/// Abstraction over downloading the OPRA database (real HTTPS fetcher or fake in tests).
pub trait OpraFetcher: Send + Sync {
    fn fetch(&self, cond: &FetchCondition) -> anyhow::Result<FetchOutcome>;
}

/// Blocking HTTPS fetcher locked to [`OPRA_HOST`]. Call from a background thread only when
/// the user asks to download or refresh headphone profiles.
pub struct HttpOpraFetcher {
    url: Url,
    allowed_host: String,
    allowed_port: Option<u16>,
    allow_http: bool,
    timeout: Duration,
    max_bytes: u64,
}

impl Default for HttpOpraFetcher {
    fn default() -> Self {
        Self::new()
    }
}

impl HttpOpraFetcher {
    /// Production fetcher: HTTPS only, locked strictly to `opra.roonlabs.net`, no redirects
    /// to any other host, 32 MiB unpacked cap, 3 minute timeout.
    pub fn new() -> HttpOpraFetcher {
        let url = Url::parse(OPRA_URL).expect("static OPRA URL");
        HttpOpraFetcher {
            url,
            allowed_host: OPRA_HOST.to_string(),
            allowed_port: Some(443),
            allow_http: false,
            timeout: OPRA_TIMEOUT,
            max_bytes: OPRA_MAX_UNPACKED_BYTES,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> HttpOpraFetcher {
        self.timeout = timeout;
        self
    }

    /// Points the fetcher at a local test server while keeping the strict same-host and
    /// same-port redirect lock active.
    #[doc(hidden)]
    pub fn with_test_url(url: &str) -> anyhow::Result<HttpOpraFetcher> {
        let parsed = Url::parse(url).context("geçersiz test adresi")?;
        let host = parsed
            .host_str()
            .ok_or_else(|| anyhow!("test adresinde sunucu adı yok"))?
            .to_ascii_lowercase();
        let allow_http = parsed.scheme() == "http";
        if parsed.scheme() != "https" && !allow_http {
            bail!("yalnızca http/https test adresleri desteklenir");
        }
        Ok(HttpOpraFetcher {
            allowed_port: parsed.port_or_known_default(),
            allowed_host: host,
            allow_http,
            url: parsed,
            timeout: OPRA_TIMEOUT,
            max_bytes: OPRA_MAX_UNPACKED_BYTES,
        })
    }

    #[cfg(test)]
    fn with_max_bytes(mut self, max_bytes: u64) -> HttpOpraFetcher {
        self.max_bytes = max_bytes;
        self
    }

    fn build_client(&self) -> anyhow::Result<Client> {
        let host = self.allowed_host.clone();
        let port = self.allowed_port;
        let allow_http = self.allow_http;
        let mut builder = Client::builder()
            .connect_timeout(OPRA_CONNECT_TIMEOUT.min(self.timeout))
            .timeout(self.timeout)
            .user_agent(concat!("Flowy/", env!("CARGO_PKG_VERSION")))
            .redirect(reqwest::redirect::Policy::custom(move |attempt| {
                let target = attempt.url();
                let scheme_ok =
                    target.scheme() == "https" || (allow_http && target.scheme() == "http");
                let host_ok = target
                    .host_str()
                    .is_some_and(|h| h.eq_ignore_ascii_case(&host));
                let port_ok = target.port_or_known_default() == port;
                if scheme_ok && host_ok && port_ok && attempt.previous().len() < MAX_REDIRECTS {
                    attempt.follow()
                } else {
                    attempt.error("redirect to a disallowed host or scheme")
                }
            }));
        if allow_http
            && matches!(
                self.allowed_host.as_str(),
                "127.0.0.1" | "localhost" | "[::1]"
            )
        {
            builder = builder.no_proxy();
        }
        builder
            .build()
            .context("OPRA HTTP istemcisi oluşturulamadı")
    }
}

impl OpraFetcher for HttpOpraFetcher {
    fn fetch(&self, cond: &FetchCondition) -> anyhow::Result<FetchOutcome> {
        if self.url.scheme() != "https" && !self.allow_http {
            bail!("yalnızca https adresleri desteklenir");
        }
        if !self
            .url
            .host_str()
            .is_some_and(|h| h.eq_ignore_ascii_case(&self.allowed_host))
        {
            bail!("izin verilmeyen OPRA sunucusu");
        }
        let client = self.build_client()?;
        let mut req = client.get(self.url.clone());
        if let Some(etag) = clean_header_value(cond.etag.as_deref(), 256) {
            req = req.header(IF_NONE_MATCH, etag);
        }
        if let Some(lm) = clean_header_value(cond.last_modified.as_deref(), 128) {
            req = req.header(IF_MODIFIED_SINCE, lm);
        }
        let resp = req.send().context("OPRA veritabanı indirilemedi")?;
        let status = resp.status();
        let etag = clean_header_value(resp.headers().get(ETAG).and_then(|v| v.to_str().ok()), 256);
        let last_modified = clean_header_value(
            resp.headers()
                .get(LAST_MODIFIED)
                .and_then(|v| v.to_str().ok()),
            128,
        );
        if status == StatusCode::NOT_MODIFIED {
            return Ok(FetchOutcome::NotModified {
                etag,
                last_modified,
            });
        }
        if !status.is_success() {
            bail!("OPRA sunucusu hata döndürdü: {status}");
        }
        // If `reqwest`'s `gzip` feature is not active and a server sends compressed bytes
        // unrequested, refuse rather than parsing binary garbage into an empty index.
        if let Some(enc) = resp
            .headers()
            .get(CONTENT_ENCODING)
            .and_then(|v| v.to_str().ok())
            && !enc.trim().is_empty()
            && !enc.trim().eq_ignore_ascii_case("identity")
        {
            bail!("desteklenmeyen OPRA içerik kodlaması: {}", enc.trim());
        }
        if resp.content_length().is_some_and(|n| n > self.max_bytes) {
            bail!("OPRA verisi boyut sınırını aştı ({} bayt)", self.max_bytes);
        }
        let profiles = parse_opra_jsonl_capped(resp, self.max_bytes)?;
        if profiles.is_empty() {
            bail!("OPRA verisinde kullanılabilir oratory1990 profili bulunamadı");
        }
        Ok(FetchOutcome::Updated {
            profiles,
            etag,
            last_modified,
        })
    }
}

/// Result of [`OpraCache::refresh`].
#[derive(Debug, Clone, PartialEq)]
pub enum RefreshOutcome {
    /// Cached index is still within the 30-day window; no network request was made.
    Fresh(OpraIndex),
    /// Server confirmed `304 Not Modified`; cached profiles kept and timestamp refreshed.
    NotModified(OpraIndex),
    /// Fresh index downloaded, parsed and persisted.
    Updated(OpraIndex),
}

impl RefreshOutcome {
    pub fn index(&self) -> &OpraIndex {
        match self {
            RefreshOutcome::Fresh(i)
            | RefreshOutcome::NotModified(i)
            | RefreshOutcome::Updated(i) => i,
        }
    }

    pub fn into_index(self) -> OpraIndex {
        match self {
            RefreshOutcome::Fresh(i)
            | RefreshOutcome::NotModified(i)
            | RefreshOutcome::Updated(i) => i,
        }
    }
}

/// Disk-backed manager for the compact OPRA headphone index.
///
/// Purely on-demand: never spawns background work and never touches the network unless the
/// caller explicitly calls [`OpraCache::refresh`].
pub struct OpraCache {
    path: PathBuf,
    clock: Clock,
}

impl OpraCache {
    pub fn new(path: PathBuf) -> OpraCache {
        OpraCache {
            path,
            clock: Arc::new(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(0)
            }),
        }
    }

    /// Stores the compact index as [`OPRA_INDEX_FILE`] inside `cache_dir`.
    pub fn in_dir(cache_dir: &Path) -> OpraCache {
        OpraCache::new(opra_index_path(cache_dir))
    }

    /// Replaces the clock (used in tests for the 30-day refresh interval).
    pub fn with_clock(mut self, clock: Clock) -> OpraCache {
        self.clock = clock;
        self
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Loads the cached index from disk without any network access.
    pub fn load(&self) -> anyhow::Result<Option<OpraIndex>> {
        OpraIndex::load(&self.path)
    }

    /// Fetches or refreshes the index on explicit user request.
    ///
    /// - When a valid index is already cached and younger than 30 days (and `force` is false),
    ///   returns [`RefreshOutcome::Fresh`] without contacting the network.
    /// - Otherwise sends a conditional request using the cached ETag / Last-Modified.
    /// - When the fetch fails, the existing index on disk is left untouched and the error is
    ///   returned.
    pub fn refresh(
        &self,
        fetcher: &dyn OpraFetcher,
        force: bool,
    ) -> anyhow::Result<RefreshOutcome> {
        let now = (self.clock)();
        // A corrupt cache file is treated as missing so a fresh download can replace it.
        let existing = OpraIndex::load(&self.path).unwrap_or_default();
        if let Some(idx) = existing.as_ref()
            && !force
            && !idx.is_stale(now)
        {
            return Ok(RefreshOutcome::Fresh(idx.clone()));
        }
        let cond = existing
            .as_ref()
            .map(|i| FetchCondition {
                etag: i.etag.clone(),
                last_modified: i.last_modified.clone(),
            })
            .unwrap_or_default();
        match fetcher.fetch(&cond)? {
            FetchOutcome::NotModified {
                etag,
                last_modified,
            } => {
                let Some(mut idx) = existing else {
                    bail!("önbellek olmadan 304 yanıtı alındı");
                };
                if cond.etag.is_none() && cond.last_modified.is_none() {
                    bail!("koşulsuz isteğe 304 yanıtı alındı");
                }
                idx.fetched_at = now;
                if etag.is_some() {
                    idx.etag = etag;
                }
                if last_modified.is_some() {
                    idx.last_modified = last_modified;
                }
                idx.save(&self.path)?;
                Ok(RefreshOutcome::NotModified(idx))
            }
            FetchOutcome::Updated {
                profiles,
                etag,
                last_modified,
            } => {
                let idx = OpraIndex {
                    version: OPRA_INDEX_VERSION,
                    fetched_at: now,
                    etag,
                    last_modified,
                    profiles,
                };
                idx.save(&self.path)?;
                Ok(RefreshOutcome::Updated(idx))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::sync::atomic::{AtomicI64, AtomicUsize};

    use super::*;

    fn sample_jsonl() -> String {
        // Deliberately out of order: eq lines appear BEFORE their products and vendors.
        [
            r#"{"type":"eq","id":"senn:hd650::oratory1990_harman","product_id":"senn::hd650","data":{"author":"oratory1990","details":"Harman Target","link":"https://www.dropbox.com/s/hd650","type":"parametric_eq","parameters":{"gain_db":-6.1,"bands":[{"type":"low_shelf","frequency":105,"gain_db":5.5,"q":0.71},{"type":"peak_dip","frequency":180,"gain_db":-2.5,"q":0.7},{"type":"high_shelf","frequency":10000,"gain_db":-1.2,"q":0.71}]}}}"#,
            r#"{"type":"eq","id":"senn:hd650::oratory1990_worn","product_id":"senn::hd650","data":{"author":"oratory1990","details":"Harman Target • worn earpads","link":"https://www.dropbox.com/s/hd650-worn","type":"parametric_eq","parameters":{"gain_db":-5.0,"bands":[{"type":"peak_dip","frequency":200,"gain_db":-2.0,"q":1.2}]}}}"#,
            // Non-oratory1990 author: must be ignored.
            r#"{"type":"eq","id":"senn:hd650::other","product_id":"senn::hd650","data":{"author":"AutoEq","details":"Other","type":"parametric_eq","parameters":{"gain_db":-4.0,"bands":[{"type":"peak_dip","frequency":100,"gain_db":4.0,"q":1.0}]}}}"#,
            // Contains a low_pass band (frequency + slope, no gain or q): entire profile skipped.
            r#"{"type":"eq","id":"senn:hd650::oratory1990_lp","product_id":"senn::hd650","data":{"author":"oratory1990","details":"Has low pass","type":"parametric_eq","parameters":{"gain_db":-2.0,"bands":[{"type":"peak_dip","frequency":100,"gain_db":2.0,"q":1.0},{"type":"low_pass","frequency":12000,"slope":12}]}}}"#,
            // Non-https link: profile kept, link dropped.
            r#"{"type":"eq","id":"sony:xm5::oratory1990_harman","product_id":"sony::xm5","data":{"author":"oratory1990","details":"ANC On","link":"http://insecure.example/xm5","type":"parametric_eq","parameters":{"gain_db":-4.5,"bands":[{"type":"peak_dip","frequency":150,"gain_db":-4.0,"q":0.9}]}}}"#,
            // Turkish-letter vendor/product for search tests.
            r#"{"type":"eq","id":"tr:sag::oratory1990","product_id":"tr::sag","data":{"author":"oratory1990","details":"Stüdyo","link":"https://example.com/tr","type":"parametric_eq","parameters":{"gain_db":-1.0,"bands":[{"type":"peak_dip","frequency":1000,"gain_db":1.0,"q":1.0}]}}}"#,
            // Broken JSON and unknown record type: skipped without failing.
            r#"{broken json"#,
            r#"{"type":"unknown_kind","id":"x","data":{}}"#,
            r#"{"type":"product","id":"senn::hd650","data":{"name":"HD 650","type":"headphones","subtype":"over_the_ear","vendor_id":"senn"}}"#,
            r#"{"type":"product","id":"sony::xm5","data":{"name":"WH-1000XM5","type":"headphones","subtype":"over_the_ear","vendor_id":"sony"}}"#,
            r#"{"type":"product","id":"tr::sag","data":{"name":"Işık Şağ-200","type":"headphones","subtype":"over_the_ear","vendor_id":"tr"}}"#,
            r#"{"type":"vendor","id":"senn","data":{"name":"Sennheiser"}}"#,
            r#"{"type":"vendor","id":"sony","data":{"name":"Sony"}}"#,
            r#"{"type":"vendor","id":"tr","data":{"name":"İstanbul Audio"}}"#,
        ]
        .join("\n")
    }

    fn sample_index() -> OpraIndex {
        OpraIndex {
            version: OPRA_INDEX_VERSION,
            fetched_at: 1_000_000,
            etag: Some("\"old\"".into()),
            last_modified: Some("Mon, 01 Jan 2024 00:00:00 GMT".into()),
            profiles: parse_opra_jsonl(Cursor::new(sample_jsonl().as_bytes())).unwrap(),
        }
    }

    #[test]
    fn clock_rollback_beyond_tolerance_expires_index() {
        let index = sample_index();
        let boundary = index.fetched_at - CLOCK_SKEW_TOLERANCE_SECS;
        assert!(!index.is_stale(boundary));
        assert!(index.is_stale(boundary - 1));
        assert!(index.is_stale(i64::MIN));
    }

    #[test]
    fn damaged_indexes_trigger_unconditional_replacement() {
        struct FullDownload;
        impl OpraFetcher for FullDownload {
            fn fetch(&self, cond: &FetchCondition) -> anyhow::Result<FetchOutcome> {
                assert_eq!(cond, &FetchCondition::default());
                let index = sample_index();
                Ok(FetchOutcome::Updated {
                    profiles: index.profiles,
                    etag: index.etag,
                    last_modified: index.last_modified,
                })
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let cache = OpraCache::in_dir(dir.path()).with_clock(Arc::new(|| 1_000_000));
        let refresh = || {
            let outcome = cache.refresh(&FullDownload, false).unwrap();
            assert!(matches!(outcome, RefreshOutcome::Updated(_)));
            assert_eq!(cache.load().unwrap().unwrap(), sample_index());
        };
        let mut partial = sample_index();
        partial.profiles[0].bands.clear();
        let mut invalid = partial.clone();
        invalid.profiles.truncate(1);
        let mut empty = sample_index();
        empty.profiles.clear();
        for (index, remaining) in [(partial, 3), (invalid, 0), (empty, 0)] {
            index.save(cache.path()).unwrap();
            let loaded = cache.load().unwrap().unwrap();
            assert_eq!(loaded.profiles.len(), remaining);
            assert!(loaded.is_stale(1_000_000));
            assert!(loaded.etag.is_none() && loaded.last_modified.is_none());
            refresh();
        }
        std::fs::write(cache.path(), b"{broken").unwrap();
        refresh();
    }

    #[test]
    fn oversized_index_preserves_previous_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = opra_index_path(dir.path());
        let old = sample_index();
        old.save(&path).unwrap();
        let before = std::fs::read(&path).unwrap();

        let mut large = sample_index();
        let mut profile = large.profiles.pop().unwrap();
        profile.vendor = "🐱".repeat(MAX_VENDOR_CHARS);
        profile.product = "🐱".repeat(MAX_PRODUCT_CHARS);
        large.profiles = (0..MAX_EQS)
            .map(|id| OpraProfile {
                id: id.to_string(),
                ..profile.clone()
            })
            .collect();
        assert!(large.save(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(OpraIndex::load(&path).unwrap().unwrap(), old);
    }

    #[test]
    fn opra_parser_handles_any_order_variants_skips_low_pass_and_enforces_https_links() {
        let profiles = parse_opra_jsonl(Cursor::new(sample_jsonl().as_bytes())).unwrap();
        assert_eq!(profiles.len(), 4);
        assert!(profiles.iter().all(|p| p.author == OPRA_AUTHOR));

        // Both HD 650 variants are preserved and distinguished by `details`.
        let hd650: Vec<_> = profiles.iter().filter(|p| p.product == "HD 650").collect();
        assert_eq!(hd650.len(), 2);
        assert_eq!(hd650[0].vendor, "Sennheiser");
        assert_eq!(hd650[0].bands.len(), 3);
        assert_eq!(hd650[0].bands[0].kind, OpraFilterKind::LowShelf);
        assert_eq!(hd650[0].bands[1].kind, OpraFilterKind::Peaking);
        assert_eq!(hd650[0].bands[2].kind, OpraFilterKind::HighShelf);
        assert_eq!(
            hd650[0].link.as_deref(),
            Some("https://www.dropbox.com/s/hd650")
        );
        assert_eq!(hd650[1].details, "Harman Target • worn earpads");

        // Non-https link dropped on XM5.
        let xm5 = profiles.iter().find(|p| p.product == "WH-1000XM5").unwrap();
        assert_eq!(xm5.link, None);
    }

    #[test]
    fn opra_parser_enforces_byte_cap_overlong_lines_band_cap_and_sane_ranges() {
        // Unpacked byte cap errors out rather than truncating silently.
        let err = parse_opra_jsonl_capped(Cursor::new(sample_jsonl().as_bytes()), 128);
        assert!(err.is_err());

        // Overlong line (> 64 KiB) and invalid UTF-8 are skipped; valid records survive.
        let mut bytes = vec![b'x'; MAX_LINE_BYTES + 100];
        bytes.push(b'\n');
        bytes.extend_from_slice(&[0xFF, 0xFE, b'\n']);
        // 21 bands (over cap) and out-of-range / NaN-like values skipped.
        let too_many_bands = (0..21)
            .map(|i| {
                format!(
                    r#"{{"type":"peak_dip","frequency":{},"gain_db":1.0,"q":1.0}}"#,
                    100 + i * 50
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        bytes.extend_from_slice(
            format!(
                r#"{{"type":"eq","id":"bad:21","product_id":"v::p","data":{{"author":"oratory1990","type":"parametric_eq","parameters":{{"gain_db":-1.0,"bands":[{too_many_bands}]}}}}}}"#
            )
            .as_bytes(),
        );
        bytes.push(b'\n');
        bytes.extend_from_slice(
            br#"{"type":"eq","id":"bad:range","product_id":"v::p","data":{"author":"oratory1990","type":"parametric_eq","parameters":{"gain_db":-1.0,"bands":[{"type":"peak_dip","frequency":999999,"gain_db":1.0,"q":1.0}]}}}"#,
        );
        bytes.push(b'\n');
        bytes.extend_from_slice(
            br#"{"type":"eq","id":"ok:1","product_id":"v::p","data":{"author":"oratory1990","type":"parametric_eq","parameters":{"gain_db":-2.0,"bands":[{"type":"peak_dip","frequency":500,"gain_db":2.0,"q":1.0}]}}}"#,
        );
        bytes.push(b'\n');
        bytes.extend_from_slice(
            br#"{"type":"product","id":"v::p","data":{"name":"Good","vendor_id":"v"}}"#,
        );
        bytes.push(b'\n');
        bytes.extend_from_slice(br#"{"type":"vendor","id":"v","data":{"name":"Brand"}}"#);
        bytes.push(b'\n');

        let parsed = parse_opra_jsonl(Cursor::new(bytes)).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].id, "ok:1");
    }

    #[test]
    fn search_is_tolerant_to_case_spaces_hyphens_turkish_and_ranks_exact_first() {
        let mut profiles = parse_opra_jsonl(Cursor::new(sample_jsonl().as_bytes())).unwrap();
        profiles.push(OpraProfile {
            id: "senn:hd650s".into(),
            vendor: "Sennheiser".into(),
            product: "HD 650S".into(),
            details: "Harman Target".into(),
            author: OPRA_AUTHOR.into(),
            link: None,
            preamp_db: -4.0,
            bands: vec![OpraBand {
                kind: OpraFilterKind::Peaking,
                frequency_hz: 1000.0,
                gain_db: 2.0,
                q: 1.0,
            }],
        });
        let index = OpraIndex {
            version: OPRA_INDEX_VERSION,
            fetched_at: 100,
            etag: None,
            last_modified: None,
            profiles,
        };

        // Exact product beats prefix even without space or with hyphen.
        for q in ["HD 650", "hd650", "hd-650", "SENNHEISER HD-650"] {
            let hits = index.search(q, 10);
            assert!(hits.len() >= 2, "query={q}");
            assert_eq!(hits[0].product, "HD 650", "query={q}");
            assert_eq!(hits[1].product, "HD 650", "query={q}");
        }
        // Prefix match still appears after exact match.
        let hits = index.search("hd650", 10);
        assert_eq!(hits.len(), 3);
        assert_eq!(hits[2].product, "HD 650S");

        // Spaces & hyphens collapsed: "WH 1000 XM5" and "wh1000xm5" find "WH-1000XM5".
        for q in ["WH 1000 XM5", "wh1000xm5", "sony xm5"] {
            let hits = index.search(q, 5);
            assert_eq!(hits.len(), 1, "query={q}");
            assert_eq!(hits[0].product, "WH-1000XM5", "query={q}");
        }

        // Turkish letters (İ/I/ı/i, Ş/ş, ğ/g, ü/u) match regardless of spelling.
        for q in [
            "istanbul isik sag 200",
            "İSTANBUL IŞIK ŞAĞ-200",
            "isik sag200",
            "istanbul studYo",
        ] {
            let hits = index.search(q, 5);
            assert_eq!(hits.len(), 1, "query={q}");
            assert_eq!(hits[0].id, "tr:sag::oratory1990", "query={q}");
        }

        // Variant detail query narrows to the worn-earpads variant.
        let worn = index.search("hd 650 worn", 5);
        assert_eq!(worn.len(), 1);
        assert_eq!(worn[0].id, "senn:hd650::oratory1990_worn");
    }

    #[test]
    fn http_fetcher_enforces_host_lock_redirect_cap_size_cap_and_304_refresh() {
        let body = sample_jsonl().into_bytes();

        // 1. Primary server supporting ETag / 304 and counting requests.
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let addr = server.server_addr().to_ip().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits2 = hits.clone();
        let body2 = body.clone();
        let srv_handle = std::thread::spawn(move || {
            for _ in 0..3 {
                let Ok(Some(rq)) = server.recv_timeout(Duration::from_secs(5)) else {
                    break;
                };
                hits2.fetch_add(1, Ordering::SeqCst);
                let inm = rq
                    .headers()
                    .iter()
                    .find(|h| h.field.equiv("If-None-Match"))
                    .map(|h| h.value.as_str().to_string());
                if inm.as_deref() == Some("\"v1\"") {
                    let etag = tiny_http::Header::from_bytes(&b"ETag"[..], &b"\"v1\""[..]).unwrap();
                    let _ = rq.respond(tiny_http::Response::empty(304).with_header(etag));
                } else {
                    let etag = tiny_http::Header::from_bytes(&b"ETag"[..], &b"\"v1\""[..]).unwrap();
                    let _ =
                        rq.respond(tiny_http::Response::from_data(body2.clone()).with_header(etag));
                }
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let now = Arc::new(AtomicI64::new(1_000_000));
        let now_clock = now.clone();
        let cache = OpraCache::in_dir(dir.path())
            .with_clock(Arc::new(move || now_clock.load(Ordering::SeqCst)));
        let fetcher =
            HttpOpraFetcher::with_test_url(&format!("http://{addr}/database_v1.jsonl")).unwrap();

        // First user-initiated fetch downloads and persists compactly.
        let first = cache.refresh(&fetcher, false).unwrap();
        assert!(matches!(first, RefreshOutcome::Updated(_)));
        assert_eq!(first.index().profiles.len(), 4);
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // Before 30 days: returns Fresh without touching the network.
        now.store(1_000_000 + OPRA_REFRESH_INTERVAL_SECS - 1, Ordering::SeqCst);
        let fresh = cache.refresh(&fetcher, false).unwrap();
        assert!(matches!(fresh, RefreshOutcome::Fresh(_)));
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // At 30 days: conditional request gets 304 Not Modified and keeps cached profiles.
        now.store(1_000_000 + OPRA_REFRESH_INTERVAL_SECS, Ordering::SeqCst);
        let revalidated = cache.refresh(&fetcher, false).unwrap();
        assert!(matches!(revalidated, RefreshOutcome::NotModified(_)));
        assert_eq!(revalidated.index().profiles.len(), 4);
        assert_eq!(
            revalidated.index().fetched_at,
            1_000_000 + OPRA_REFRESH_INTERVAL_SECS
        );
        assert_eq!(hits.load(Ordering::SeqCst), 2);

        // When a refresh fails, the old index on disk remains intact.
        struct FailingFetcher;
        impl OpraFetcher for FailingFetcher {
            fn fetch(&self, _: &FetchCondition) -> anyhow::Result<FetchOutcome> {
                bail!("network down");
            }
        }
        assert!(cache.refresh(&FailingFetcher, true).is_err());
        let still_there = cache.load().unwrap().expect("old index kept");
        assert_eq!(still_there.profiles.len(), 4);

        // Size cap enforced during streaming download.
        let tiny_cap = HttpOpraFetcher::with_test_url(&format!("http://{addr}/database_v1.jsonl"))
            .unwrap()
            .with_max_bytes(64);
        assert!(tiny_cap.fetch(&FetchCondition::default()).is_err());
        let _ = srv_handle.join();

        // Redirect to a different host is refused.
        let redir = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let redir_addr = redir.server_addr().to_ip().unwrap();
        let redir_handle = std::thread::spawn(move || {
            if let Ok(Some(rq)) = redir.recv_timeout(Duration::from_secs(5)) {
                let loc = tiny_http::Header::from_bytes(
                    &b"Location"[..],
                    &b"https://evil.example/database_v1.jsonl"[..],
                )
                .unwrap();
                let _ = rq.respond(tiny_http::Response::empty(302).with_header(loc));
            }
        });
        let redir_fetcher =
            HttpOpraFetcher::with_test_url(&format!("http://{redir_addr}/database_v1.jsonl"))
                .unwrap();
        assert!(redir_fetcher.fetch(&FetchCondition::default()).is_err());
        let _ = redir_handle.join();
    }
}
