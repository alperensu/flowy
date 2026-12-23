//! Playlist files from other apps, read locally and without any network access:
//!
//! * CSV / tab-separated tables: Exportify, Apple Music text export, spreadsheets ([`csv`]);
//! * Apple Music / iTunes library XML ([`plist`]);
//! * M3U / M3U8 ([`m3u`]);
//! * plain text, one song per line ([`plain`]).
//!
//! The files are untrusted. Every reader enforces [`FormatLimits`] (file size, rows,
//! nesting, playlists, tracks), refuses XML entity declarations, never opens or follows a
//! path or URL found inside a file, and returns an error instead of panicking on
//! malformed input. The format is recognised from the content; the file name is only a
//! hint (an Android document copy may have lost its extension).

mod csv;
mod decode;
mod m3u;
mod plain;
mod plist;

use std::collections::HashSet;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::spotify_export::PlaylistForMatching;
use crate::types::{SourceKind, SourceTrack};

/// Hard limits for untrusted playlist files. [`FormatLimits::default`] is the production
/// policy; tests use smaller values.
#[derive(Debug, Clone)]
pub struct FormatLimits {
    /// CSV, M3U and text files (16 MiB).
    pub max_text_bytes: u64,
    /// Library XML (64 MiB).
    pub max_xml_bytes: u64,
    /// Rows / lines / records of a table or text file (200 000).
    pub max_rows: usize,
    /// One text line (4 KiB); longer lines are skipped.
    pub max_line_bytes: usize,
    /// XML element nesting (24).
    pub max_depth: usize,
    /// Tracks kept from a library (200 000).
    pub max_library_tracks: usize,
    /// Playlists kept from a library (500).
    pub max_playlists: usize,
    /// Playlist item references over all playlists (1 000 000).
    pub max_playlist_refs: usize,
    /// Tracks kept per list ([`crate::MAX_MATCH_TRACKS`]).
    pub max_list_tracks: usize,
    /// Text kept for the lists of a library, estimated in bytes (128 MiB). Charged while
    /// the song records are copied into the lists, so a file that points at the same long
    /// record many times cannot multiply it.
    pub max_output_bytes: usize,
    /// Columns read from a table row (64); the rest are dropped while scanning.
    pub max_columns: usize,
}

impl Default for FormatLimits {
    fn default() -> Self {
        const MIB: u64 = 1024 * 1024;
        FormatLimits {
            max_text_bytes: 16 * MIB,
            max_xml_bytes: 64 * MIB,
            max_rows: 200_000,
            max_line_bytes: 4096,
            max_depth: 24,
            max_library_tracks: 200_000,
            max_playlists: 500,
            max_playlist_refs: 1_000_000,
            max_list_tracks: crate::MAX_MATCH_TRACKS,
            max_output_bytes: 128 * 1024 * 1024,
            max_columns: 64,
        }
    }
}

/// Why a file could not be read. The app turns these into translated messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileError {
    Cancelled,
    /// Could not open or read the file.
    Unreadable,
    /// Larger than the limit (bytes).
    TooLarge(u64),
    /// Binary data, not text.
    Binary,
    Empty,
    /// No supported format recognised.
    Unrecognized,
    /// Recognised, but no song in it.
    NoTracks,
    /// Broken file of a recognised format.
    Malformed,
    /// XML entity declaration or custom entity reference.
    XmlForbidden,
    /// Too many rows, too deep, too many items.
    TooComplex,
}

/// Something the user should know about a file that was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileWarning {
    /// Rows or lines without a usable title.
    SkippedRows(usize),
    /// The same song twice in one list (merged).
    DuplicatesMerged(usize),
    /// A list longer than the limit (`name`, original length); the first songs were kept.
    ListTruncated { name: String, total: usize },
    /// Playlists beyond the limit were left out.
    ListsDropped(usize),
    /// Podcasts, films, videos and audiobooks of a library were left out.
    NonAudioSkipped(usize),
    /// The library has more songs than are read; some playlist songs may be missing.
    LibraryTruncated,
}

/// A file read into lists ready for the matcher.
#[derive(Debug, Clone, PartialEq)]
pub struct ReadFile {
    pub kind: SourceKind,
    /// Never empty. A list name may be empty (the app supplies a default).
    pub lists: Vec<PlaylistForMatching>,
    pub warnings: Vec<FileWarning>,
}

/// Largest pasted text accepted by [`read_playlist_text`] (4 MiB).
pub const MAX_PASTED_BYTES: usize = 4 * 1024 * 1024;

/// List name from the file name. The Android document bridge copies a picked file to
/// `doc-import/<8 hex>-<name>` (`DocBridge.copyToCache`): that prefix is not part of the name.
/// A file elsewhere keeps its name, whatever it looks like.
fn stem_name(path: &Path) -> String {
    let bridged = path
        .parent()
        .and_then(Path::file_name)
        .is_some_and(|d| d == "doc-import");
    path.file_stem()
        .and_then(|s| s.to_str())
        .map(|s| match s.split_once('-') {
            Some((p, rest))
                if bridged && p.len() == 8 && p.bytes().all(|b| b.is_ascii_hexdigit()) =>
            {
                rest
            }
            _ => s,
        })
        .map(|s| decode::clean(&s.replace('_', " ")))
        .unwrap_or_default()
}

fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default()
}

/// Merges repeated (title, first artist) pairs, keeping the first. Returns the count.
fn dedupe(tracks: &mut Vec<SourceTrack>) -> usize {
    let before = tracks.len();
    let mut seen = HashSet::new();
    // Two records of the same title and artist stay apart when something tells the
    // versions apart: a different Spotify id or a different length.
    tracks.retain(|t| {
        seen.insert((
            t.title.to_lowercase(),
            t.artists
                .first()
                .map(|a| a.to_lowercase())
                .unwrap_or_default(),
            t.spotify_id.clone(),
            t.duration_ms,
        ))
    });
    before - tracks.len()
}

fn single_list(
    kind: SourceKind,
    name: String,
    mut tracks: Vec<SourceTrack>,
    skipped: usize,
    limits: &FormatLimits,
) -> Result<ReadFile, FileError> {
    let mut warnings = Vec::new();
    if skipped > 0 {
        warnings.push(FileWarning::SkippedRows(skipped));
    }
    let merged = dedupe(&mut tracks);
    if merged > 0 {
        warnings.push(FileWarning::DuplicatesMerged(merged));
    }
    if tracks.is_empty() {
        return Err(FileError::NoTracks);
    }
    if tracks.len() > limits.max_list_tracks {
        warnings.push(FileWarning::ListTruncated {
            name: name.clone(),
            total: tracks.len(),
        });
        tracks.truncate(limits.max_list_tracks);
    }
    Ok(ReadFile {
        kind,
        lists: vec![PlaylistForMatching {
            name,
            description: None,
            tracks,
        }],
        warnings,
    })
}

/// Opens a regular file and returns it with its length. A pipe or device is refused before
/// opening it (opening a pipe can block for ever); the type and length used afterwards are
/// those of the opened file, not of whatever the path names later.
pub fn open_regular(path: &Path) -> std::io::Result<(File, u64)> {
    let refused = || std::io::Error::from(std::io::ErrorKind::InvalidInput);
    if !std::fs::metadata(path)?.is_file() {
        return Err(refused());
    }
    let file = File::open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(refused());
    }
    Ok((file, meta.len()))
}

/// Reads a playlist file from disk. The extension is a hint only.
pub fn read_playlist_file(path: &Path, cancel: &AtomicBool) -> Result<ReadFile, FileError> {
    read_playlist_file_with(path, cancel, &FormatLimits::default())
}

pub fn read_playlist_file_with(
    path: &Path,
    cancel: &AtomicBool,
    limits: &FormatLimits,
) -> Result<ReadFile, FileError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(FileError::Cancelled);
    }
    let (mut file, len) = open_regular(path).map_err(|_| FileError::Unreadable)?;
    if len == 0 {
        return Err(FileError::Empty);
    }
    let mut head = Vec::new();
    (&mut file)
        .take(4096)
        .read_to_end(&mut head)
        .map_err(|_| FileError::Unreadable)?;
    let ext = extension(path);
    let name = stem_name(path);
    if looks_like_xml(&head) {
        let utf16 = decode::utf16_kind(&head);
        return read_library(&mut file, utf16, len, &name, limits, cancel);
    }
    if len > limits.max_text_bytes {
        return Err(FileError::TooLarge(limits.max_text_bytes));
    }
    let mut bytes = head;
    (&mut file)
        .take(limits.max_text_bytes + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| FileError::Unreadable)?;
    read_playlist_bytes(&bytes, &name, &ext, cancel, limits)
}

/// First bytes look like an XML document (UTF-8, or UTF-16 with or without a BOM).
fn looks_like_xml(head: &[u8]) -> bool {
    let text = match decode::utf16_kind(head) {
        Some((be, skip)) => {
            let units = head[skip..].as_chunks::<2>().0.iter().map(|p| {
                if be {
                    u16::from_be_bytes([p[0], p[1]])
                } else {
                    u16::from_le_bytes([p[0], p[1]])
                }
            });
            char::decode_utf16(units)
                .map(|r| r.unwrap_or('\u{FFFD}'))
                .collect::<String>()
        }
        None => String::from_utf8_lossy(head).into_owned(),
    };
    let t = text
        .trim_start_matches('\u{FEFF}')
        .trim_start()
        .to_ascii_lowercase();
    t.starts_with("<?xml") || t.starts_with("<plist") || t.starts_with("<!doctype plist")
}

/// Splits on `\n`, `\r\n` and a lone `\r` (old Mac files). The empty pieces of a `\r\n`
/// pair are skipped by the readers (blank lines are never songs).
pub(super) fn split_lines(text: &str) -> impl Iterator<Item = &str> {
    text.split(['\n', '\r'])
}

fn read_library(
    file: &mut File,
    utf16: Option<(bool, usize)>,
    len: u64,
    name: &str,
    limits: &FormatLimits,
    cancel: &AtomicBool,
) -> Result<ReadFile, FileError> {
    if len > limits.max_xml_bytes {
        return Err(FileError::TooLarge(limits.max_xml_bytes));
    }
    file.seek(SeekFrom::Start(0))
        .map_err(|_| FileError::Unreadable)?;
    // The stream is capped at the limit whatever the metadata said.
    let src = BufReader::with_capacity(64 * 1024, file.take(limits.max_xml_bytes + 1));
    library_to_file(read_xml(src, utf16, limits, cancel)?, name)
}

/// The library XML of a source in any supported encoding (`utf16`: see
/// [`decode::utf16_kind`]), always as a stream. A BOM is skipped.
fn read_xml(
    mut src: impl BufRead,
    utf16: Option<(bool, usize)>,
    limits: &FormatLimits,
    cancel: &AtomicBool,
) -> Result<plist::Library, FileError> {
    let bom = match utf16 {
        Some((_, skip)) => skip,
        None => {
            let head = src.fill_buf().map_err(|_| FileError::Unreadable)?;
            if head.starts_with(&[0xEF, 0xBB, 0xBF]) {
                3
            } else {
                0
            }
        }
    };
    std::io::copy(&mut (&mut src).take(bom as u64), &mut std::io::sink())
        .map_err(|_| FileError::Unreadable)?;
    match utf16 {
        Some((be, _)) => plist::read(decode::Utf16Reader::new(src, be), limits, cancel),
        None => plist::read(src, limits, cancel),
    }
}

fn library_to_file(lib: plist::Library, name: &str) -> Result<ReadFile, FileError> {
    let mut warnings = Vec::new();
    let mut lists = lib.lists;
    let mut merged_total = lib.merged;
    for l in &mut lists {
        merged_total += dedupe(&mut l.tracks);
    }
    lists.retain(|l| !l.tracks.is_empty());
    if lib.non_audio > 0 {
        warnings.push(FileWarning::NonAudioSkipped(lib.non_audio));
    }
    if merged_total > 0 {
        warnings.push(FileWarning::DuplicatesMerged(merged_total));
    }
    if lib.dropped_lists > 0 {
        warnings.push(FileWarning::ListsDropped(lib.dropped_lists));
    }
    for (name, total) in lib.truncated_lists {
        warnings.push(FileWarning::ListTruncated { name, total });
    }
    if lib.library_truncated {
        warnings.push(FileWarning::LibraryTruncated);
    }
    if lists.is_empty() {
        return Err(FileError::NoTracks);
    }
    for (i, l) in lists.iter_mut().enumerate() {
        if l.name.is_empty() {
            // A single unnamed list takes the file name; others stay unnamed (app default).
            if i == 0 && !name.is_empty() {
                l.name = name.to_owned();
            }
        }
    }
    Ok(ReadFile {
        kind: SourceKind::AppleLibrary,
        lists,
        warnings,
    })
}

/// Reads text typed or pasted by the user: a table, an M3U or one song per line.
pub fn read_playlist_text(text: &str, cancel: &AtomicBool) -> Result<ReadFile, FileError> {
    if text.len() > MAX_PASTED_BYTES {
        return Err(FileError::TooLarge(MAX_PASTED_BYTES as u64));
    }
    read_playlist_bytes(text.as_bytes(), "", "", cancel, &FormatLimits::default())
}

/// Content-sniffing reader for text formats. `ext` is lower-case without the dot.
pub fn read_playlist_bytes(
    bytes: &[u8],
    name: &str,
    ext: &str,
    cancel: &AtomicBool,
    limits: &FormatLimits,
) -> Result<ReadFile, FileError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(FileError::Cancelled);
    }
    if bytes.len() as u64 > limits.max_text_bytes {
        return Err(FileError::TooLarge(limits.max_text_bytes));
    }
    if looks_like_xml(&bytes[..bytes.len().min(4096)]) {
        // Pasted or small XML: same reader as a file.
        let utf16 = decode::utf16_kind(bytes);
        return library_to_file(read_xml(bytes, utf16, limits, cancel)?, name);
    }
    let text = decode::decode(bytes)?;
    let probe = text.trim_start_matches('\u{FEFF}').trim_start();
    if probe.is_empty() {
        return Err(FileError::Empty);
    }
    let is_m3u = matches!(ext, "m3u" | "m3u8")
        || probe.starts_with("#EXTM3U")
        || split_lines(probe)
            .filter(|l| !l.is_empty())
            .take(5)
            .any(|l| l.starts_with("#EXTINF:"));
    if is_m3u {
        let m = m3u::read(&text, limits)?;
        let name = m.name.unwrap_or_else(|| name.to_owned());
        return single_list(SourceKind::M3u, name, m.tracks, m.skipped, limits);
    }
    let table_hint = matches!(ext, "csv" | "tsv");
    if let Some((kind, tracks, skipped)) = csv::read_table(&text, limits, table_hint)? {
        return single_list(kind, name.to_owned(), tracks, skipped, limits);
    }
    if table_hint {
        return Err(FileError::Unrecognized);
    }
    // Plain text is the fallback, but markup, JSON and archives are not song lists.
    if probe.starts_with(['<', '{']) || probe.starts_with("PK") && ext != "txt" {
        return Err(FileError::Unrecognized);
    }
    let (tracks, skipped) = plain::read_lines(&text, limits)?;
    single_list(
        SourceKind::PlainText,
        name.to_owned(),
        tracks,
        skipped,
        limits,
    )
}

#[cfg(test)]
mod tests;
