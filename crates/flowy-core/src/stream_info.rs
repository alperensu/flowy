//! Facts about the stream of the current track, for the "Şarkı ayrıntıları" panel. Everything
//! here is already known to the app (the resolved [`AudioStream`], the cache index and the
//! cached file's own header); nothing is fetched.

use std::io::Read;
use std::path::Path;

use flowy_plugin_api::{AudioCodec, AudioStream};

/// What the controller knows about the stream it handed to the engine.
#[derive(Debug, Clone, PartialEq)]
pub struct StreamInfo {
    /// [`crate::track_key`] of the track.
    pub key: String,
    pub codec: String,
    /// Provider-announced bitrate in kbit/s; 0 when unknown (a cached file carries none).
    pub bitrate_kbps: u32,
    pub content_length: Option<u64>,
    /// Loudness relative to the reference (dB); positive values are turned down.
    pub loudness_db: Option<f32>,
    /// Played from a complete file in the audio cache (no network).
    pub from_cache: bool,
}

pub fn codec_label(c: &AudioCodec) -> String {
    match c {
        AudioCodec::Aac => "AAC".into(),
        AudioCodec::Opus => "Opus".into(),
        AudioCodec::Mp3 => "MP3".into(),
        AudioCodec::Flac => "FLAC".into(),
        AudioCodec::Other(s) => s.clone(),
    }
}

impl StreamInfo {
    pub fn new(key: String, stream: &AudioStream, from_cache: bool) -> StreamInfo {
        StreamInfo {
            key,
            codec: codec_label(&stream.codec),
            bitrate_kbps: stream.bitrate / if stream.bitrate >= 1_000 { 1000 } else { 1 },
            content_length: stream.content_length,
            loudness_db: stream.loudness_db,
            from_cache,
        }
    }
}

/// Everything the app already knows about one track's audio, for "Şarkı ayrıntıları".
#[derive(Debug, Clone, PartialEq)]
pub struct TrackDetails {
    /// [`crate::track_key`] of the track.
    pub key: String,
    /// The stream the controller last loaded for this track (this session), if any.
    pub stream: Option<StreamInfo>,
    /// The audio cache row of the track's complete file, if it has one.
    pub cache: Option<CacheDetails>,
    /// Sample rate and channels read from that file's own header.
    pub audio: Option<Mp4Audio>,
    /// The "other recording" the user chose, if any.
    pub alternative: Option<flowy_store::Alternative>,
    /// How the track was matched when it came from an import.
    pub import: Option<flowy_store::ImportMatch>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CacheDetails {
    pub bytes: u64,
    /// Downloaded on purpose (never evicted) rather than cached while playing.
    pub pinned: bool,
    /// YouTube format number of the cached stream ("140"); "0" when unknown.
    pub itag: String,
    pub loudness_db: Option<f32>,
}

/// Container and nominal bitrate of a YouTube audio format (`itag`); `None` if unknown.
pub fn itag_info(itag: &str) -> Option<(&'static str, u32)> {
    Some(match itag {
        "139" => ("MP4 (M4A)", 48),
        "140" => ("MP4 (M4A)", 128),
        "141" => ("MP4 (M4A)", 256),
        "249" => ("WebM", 50),
        "250" => ("WebM", 70),
        "251" => ("WebM", 160),
        _ => return None,
    })
}

/// Audio facts read from an MP4 file's own header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mp4Audio {
    /// `ftyp` major brand, e.g. `M4A`.
    pub brand: String,
    pub sample_rate: u32,
    pub channels: u16,
}

const MAX_HEAD: u64 = 1024 * 1024;

/// Reads the head of a cached `.m4a` file (up to 1 MiB) and returns its sample rate and
/// channel count. `None` if it is not a readable MP4 audio file.
pub fn read_mp4_audio(path: &Path) -> Option<Mp4Audio> {
    let mut head = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(MAX_HEAD)
        .read_to_end(&mut head)
        .ok()?;
    parse_mp4_audio(&head)
}

fn box_at(data: &[u8], at: usize) -> Option<(&[u8; 4], usize, usize)> {
    let size = u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?) as usize;
    let kind: &[u8; 4] = data.get(at + 4..at + 8)?.try_into().ok()?;
    // size 0: to the end of the data; 1: 64-bit size (not needed for the boxes we walk).
    let size = match size {
        0 => data.len() - at,
        1 => return None,
        n => n,
    };
    (size >= 8).then_some((kind, at + 8, (at + size).min(data.len())))
}

pub fn parse_mp4_audio(data: &[u8]) -> Option<Mp4Audio> {
    let (kind, body, _) = box_at(data, 0)?;
    if kind != b"ftyp" {
        return None;
    }
    let brand = String::from_utf8_lossy(data.get(body..body + 4)?)
        .trim()
        .to_string();
    // moov → trak → mdia → minf → stbl → stsd → mp4a
    let mut scope = (0usize, data.len());
    for name in [b"moov", b"trak", b"mdia", b"minf", b"stbl"] {
        scope = find_box(data, scope, name)?;
    }
    let (stsd, end) = find_box(data, scope, b"stsd")?;
    // stsd: version/flags (4) + entry count (4), then the entries.
    let entries = (stsd + 8, end);
    let (entry, _) = find_box(data, entries, b"mp4a")?;
    // AudioSampleEntry: 6 reserved + 2 index + 8 reserved, then channels, size, 4, rate 16.16.
    let channels = u16::from_be_bytes(data.get(entry + 16..entry + 18)?.try_into().ok()?);
    let rate = u32::from_be_bytes(data.get(entry + 24..entry + 28)?.try_into().ok()?) >> 16;
    (rate > 0 && channels > 0).then_some(Mp4Audio {
        brand,
        sample_rate: rate,
        channels,
    })
}

/// The body range of the first box called `name` inside `scope` (body start, end).
fn find_box(data: &[u8], scope: (usize, usize), name: &[u8; 4]) -> Option<(usize, usize)> {
    let (mut at, end) = scope;
    // A trak can be audio or video: walk all of them for the one that has what we want.
    while at + 8 <= end {
        let (kind, body, next) = box_at(data, at)?;
        if kind == name {
            return Some((body, next));
        }
        at = next;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(kind);
        v.extend_from_slice(body);
        v
    }

    fn m4a(rate: u32, channels: u16) -> Vec<u8> {
        let mut entry = vec![0u8; 16];
        entry.extend_from_slice(&channels.to_be_bytes());
        entry.extend_from_slice(&16u16.to_be_bytes());
        entry.extend_from_slice(&[0; 4]);
        entry.extend_from_slice(&(rate << 16).to_be_bytes());
        let mut stsd = vec![0, 0, 0, 0, 0, 0, 0, 1];
        stsd.extend(bx(b"mp4a", &entry));
        let stbl = bx(b"stbl", &bx(b"stsd", &stsd));
        let minf = bx(b"minf", &stbl);
        let mdia = bx(b"mdia", &minf);
        let trak = bx(b"trak", &mdia);
        let mut out = bx(b"ftyp", b"M4A \0\0\0\0M4A mp42isom");
        out.extend(bx(b"moov", &trak));
        out
    }

    #[test]
    fn reads_rate_channels_and_brand() {
        let got = parse_mp4_audio(&m4a(44_100, 2)).unwrap();
        assert_eq!(
            got,
            Mp4Audio {
                brand: "M4A".into(),
                sample_rate: 44_100,
                channels: 2
            }
        );
        assert_eq!(
            parse_mp4_audio(&m4a(48_000, 1)).unwrap().sample_rate,
            48_000
        );
    }

    #[test]
    fn rejects_non_mp4_and_truncated_data() {
        assert_eq!(parse_mp4_audio(b"ID3\x03\0\0\0\0\0\0xxxxxxxx"), None);
        assert_eq!(parse_mp4_audio(&[]), None);
        let full = m4a(44_100, 2);
        assert_eq!(parse_mp4_audio(&full[..full.len() - 10]), None);
    }

    #[test]
    fn itag_table_and_bitrate_units() {
        assert_eq!(itag_info("140"), Some(("MP4 (M4A)", 128)));
        assert_eq!(itag_info("0"), None);
        let s = AudioStream {
            url: String::new(),
            codec: AudioCodec::Aac,
            bitrate: 128_000,
            content_length: Some(10),
            expires_at: None,
            loudness_db: Some(3.5),
            headers: vec![],
        };
        let info = StreamInfo::new("p:i".into(), &s, false);
        assert_eq!(info.bitrate_kbps, 128);
        assert_eq!(info.codec, "AAC");
    }
}
