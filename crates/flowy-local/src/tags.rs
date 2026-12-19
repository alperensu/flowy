//! Tag reading (lofty) with hard limits. Everything read from a file is untrusted: fields are
//! trimmed, stripped of control characters and cut to [`MAX_FIELD_CHARS`].

use std::ffi::OsStr;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use lofty::config::{GlobalOptions, ParseOptions, ParsingMode, apply_global_options};
use lofty::file::{AudioFile, FileType, TaggedFileExt};
use lofty::picture::PictureType;
use lofty::probe::Probe;
use lofty::tag::{Accessor, ItemKey, Tag};
use sha2::{Digest, Sha256};

/// ID3v2 tags announcing more than this are not parsed.
pub const MAX_ID3_TAG_BYTES: u64 = 16 * 1024 * 1024;
/// Characters kept of each text field.
pub const MAX_FIELD_CHARS: usize = 256;
/// Artists kept per track.
pub const MAX_ARTISTS: usize = 8;
/// Compressed cover bytes accepted.
pub const MAX_COVER_BYTES: usize = 4 * 1024 * 1024;
/// Per-item allocation cap handed to the tag parser (cover plus headroom).
const ALLOCATION_LIMIT: usize = MAX_COVER_BYTES + 512 * 1024;

/// What the scanner takes from one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedTags {
    pub container: &'static str,
    pub duration_ms: Option<u64>,
    /// Title for display: the tag, or the file name when the tag has none.
    pub title: String,
    /// The tag's own title (`None` when absent); the file name never counts as identity.
    pub raw_title: Option<String>,
    pub artists: Vec<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub disc_no: Option<u32>,
    pub track_no: Option<u32>,
    pub year: Option<u32>,
    /// Embedded front cover (or the first picture), at most [`MAX_COVER_BYTES`].
    pub cover: Option<Vec<u8>>,
}

impl ParsedTags {
    /// Digest of what identifies the recording, to recognise a moved file.
    pub fn signature(&self) -> String {
        let mut h = Sha256::new();
        for part in [
            self.raw_title.as_deref().unwrap_or(""),
            &self.artists.join("\u{1f}"),
            self.album.as_deref().unwrap_or(""),
            self.album_artist.as_deref().unwrap_or(""),
            self.container,
        ] {
            h.update(part.as_bytes());
            h.update([0]);
        }
        h.update(self.duration_ms.unwrap_or(0).to_le_bytes());
        h.update(self.track_no.unwrap_or(0).to_le_bytes());
        h.update(self.disc_no.unwrap_or(0).to_le_bytes());
        h.update(self.year.unwrap_or(0).to_le_bytes());
        h.finalize()
            .iter()
            .take(16)
            .map(|b| format!("{b:02x}"))
            .collect()
    }
}

/// Hard budget before any tag parsing: a leading ID3v2 header that announces more than
/// [`MAX_ID3_TAG_BYTES`] is refused (lofty's own compressed-frame support is compiled out).
fn refuse_oversized_id3(file: &mut File) -> anyhow::Result<()> {
    let mut head = [0u8; 10];
    let n = file.read(&mut head)?;
    file.seek(SeekFrom::Start(0))?;
    if n == 10 && &head[..3] == b"ID3" {
        let size = (u64::from(head[6] & 0x7f) << 21)
            | (u64::from(head[7] & 0x7f) << 14)
            | (u64::from(head[8] & 0x7f) << 7)
            | u64::from(head[9] & 0x7f);
        if size > MAX_ID3_TAG_BYTES {
            anyhow::bail!("etiket bütçesi aşıldı");
        }
    }
    Ok(())
}

/// Container name for a supported extension (case-insensitive).
pub fn container_for_ext(ext: &OsStr) -> Option<&'static str> {
    match ext.to_str()?.to_ascii_lowercase().as_str() {
        "mp3" => Some("mp3"),
        "flac" => Some("flac"),
        "m4a" => Some("m4a"),
        "ogg" | "oga" => Some("ogg"),
        "opus" => Some("opus"),
        "wav" => Some("wav"),
        _ => None,
    }
}

fn allowed(container: &str, ft: FileType) -> bool {
    match container {
        "mp3" => ft == FileType::Mpeg,
        "flac" => ft == FileType::Flac,
        "m4a" => ft == FileType::Mp4,
        "ogg" | "opus" => matches!(ft, FileType::Vorbis | FileType::Opus),
        "wav" => ft == FileType::Wav,
        _ => false,
    }
}

fn clean(text: &str) -> Option<String> {
    let cleaned: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(MAX_FIELD_CHARS * 2)
        .collect();
    let trimmed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let cut: String = trimmed.chars().take(MAX_FIELD_CHARS).collect();
    (!cut.is_empty()).then_some(cut)
}

fn stem_title(rel_path: &str) -> String {
    let name = rel_path.rsplit('/').next().unwrap_or(rel_path);
    let stem = Path::new(name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(name);
    clean(stem).unwrap_or_else(|| "Adsız".to_string())
}

fn pick_tag(tags: &[Tag], primary: Option<&Tag>) -> Option<usize> {
    let primary_type = primary.map(Tag::tag_type);
    primary_type
        .and_then(|t| tags.iter().position(|x| x.tag_type() == t))
        .or(if tags.is_empty() { None } else { Some(0) })
}

/// Reads tags and properties from an opened file. `rel_path` supplies the title fallback.
pub(crate) fn read_tags(mut file: File, rel_path: &str) -> anyhow::Result<ParsedTags> {
    let ext = Path::new(rel_path).extension().unwrap_or_default();
    let container =
        container_for_ext(ext).ok_or_else(|| anyhow::anyhow!("desteklenmeyen biçim"))?;
    refuse_oversized_id3(&mut file)?;
    apply_global_options(GlobalOptions::new().allocation_limit(ALLOCATION_LIMIT));
    let options = ParseOptions::new()
        .parsing_mode(ParsingMode::BestAttempt)
        .read_cover_art(true);
    let probe = Probe::new(BufReader::new(file))
        .options(options)
        .guess_file_type()?;
    let ft = probe
        .file_type()
        .ok_or_else(|| anyhow::anyhow!("biçim tanınamadı"))?;
    if !allowed(container, ft) {
        anyhow::bail!("dosya içeriği uzantıyla uyuşmuyor");
    }
    let tagged = probe.read()?;
    let duration = tagged.properties().duration().as_millis() as u64;
    let tag = pick_tag(tagged.tags(), tagged.primary_tag()).map(|i| &tagged.tags()[i]);

    let mut out = ParsedTags {
        container,
        duration_ms: (duration > 0).then_some(duration),
        title: stem_title(rel_path),
        raw_title: None,
        artists: Vec::new(),
        album: None,
        album_artist: None,
        disc_no: None,
        track_no: None,
        year: None,
        cover: None,
    };
    let Some(tag) = tag else { return Ok(out) };
    if let Some(title) = tag.title().and_then(|t| clean(&t)) {
        out.title = title.clone();
        out.raw_title = Some(title);
    }
    for a in tag.get_strings(ItemKey::TrackArtist) {
        if let Some(a) = clean(a)
            && !out.artists.contains(&a)
            && out.artists.len() < MAX_ARTISTS
        {
            out.artists.push(a);
        }
    }
    out.album = tag.album().and_then(|t| clean(&t));
    out.album_artist = tag.get_string(ItemKey::AlbumArtist).and_then(clean);
    out.disc_no = tag.disk().filter(|n| *n > 0);
    out.track_no = tag.track().filter(|n| *n > 0);
    out.year = tag.date().map(|d| u32::from(d.year)).filter(|y| *y > 0);
    let picture = tag
        .get_picture_type(PictureType::CoverFront)
        .or_else(|| tag.pictures().first());
    if let Some(p) = picture
        && p.data().len() <= MAX_COVER_BYTES
    {
        out.cover = Some(p.data().to_vec());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_trims_strips_and_cuts() {
        assert_eq!(clean("  a\tb\nc  ").as_deref(), Some("a b c"));
        assert_eq!(clean("   "), None);
        assert_eq!(
            clean(&"x".repeat(1000)).unwrap().chars().count(),
            MAX_FIELD_CHARS
        );
    }

    #[test]
    fn stem_is_the_title_fallback() {
        assert_eq!(stem_title("Albüm/01 - Şarkı.mp3"), "01 - Şarkı");
    }

    #[test]
    fn extensions() {
        assert_eq!(container_for_ext(OsStr::new("MP3")), Some("mp3"));
        assert_eq!(container_for_ext(OsStr::new("oga")), Some("ogg"));
        assert_eq!(container_for_ext(OsStr::new("txt")), None);
    }
}
