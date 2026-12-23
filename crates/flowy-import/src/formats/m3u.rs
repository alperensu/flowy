//! M3U / M3U8. Only `#EXTINF` text (and `#PLAYLIST`) is read. The path or URL line after
//! it is never opened, joined, resolved or logged; without `#EXTINF` the file name part is
//! used as plain text ("Artist - Title.mp3" → "Artist - Title").

use super::FormatLimits;
use super::decode::{DurationUnit, clean, parse_duration};
use super::plain::line_to_track;
use crate::types::SourceTrack;

const AUDIO_EXT: &[&str] = &[
    "mp3", "flac", "m4a", "aac", "ogg", "opus", "wav", "wma", "aiff", "ape", "mp4", "webm", "mka",
    "alac",
];

/// File name part of a path or URL as text (no I/O): last `/` or `\` segment, query
/// dropped, `%XX` decoded, known audio extension and `_` removed.
fn name_from_location(line: &str) -> String {
    // Query and fragment belong to URLs only: "AC#DC - Thunderstruck.mp3" is a file name.
    let line = if line.contains("://") {
        line.split(['?', '#']).next().unwrap_or("")
    } else {
        line
    };
    let seg = line.rsplit(['/', '\\']).next().unwrap_or("");
    let mut bytes = Vec::with_capacity(seg.len());
    let raw = seg.as_bytes();
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%'
            && i + 2 < raw.len()
            && let (Some(h), Some(l)) = (
                (raw[i + 1] as char).to_digit(16),
                (raw[i + 2] as char).to_digit(16),
            )
        {
            bytes.push((h * 16 + l) as u8);
            i += 3;
            continue;
        }
        bytes.push(raw[i]);
        i += 1;
    }
    let decoded = String::from_utf8_lossy(&bytes).into_owned();
    let stem = match decoded.rsplit_once('.') {
        Some((stem, ext)) if AUDIO_EXT.contains(&ext.to_ascii_lowercase().as_str()) => stem,
        _ => decoded.as_str(),
    };
    stem.replace('_', " ")
}

/// Result of reading one M3U text.
pub(super) struct M3u {
    pub name: Option<String>,
    pub tracks: Vec<SourceTrack>,
    pub skipped: usize,
}

pub(super) fn read(text: &str, limits: &FormatLimits) -> Result<M3u, super::FileError> {
    let mut out = M3u {
        name: None,
        tracks: Vec::new(),
        skipped: 0,
    };
    let mut pending: Option<(Option<u64>, String)> = None;
    let mut lines = 0usize;
    for raw in super::split_lines(text) {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        lines += 1;
        if lines > limits.max_rows {
            return Err(super::FileError::TooComplex);
        }
        if line.len() > limits.max_line_bytes {
            pending = None;
            out.skipped += 1;
            continue;
        }
        if let Some(rest) = line.strip_prefix('#') {
            if let Some(info) = rest.strip_prefix("EXTINF:") {
                // "<seconds>[ key=value ...],<display title>"
                let (head, display) = info.split_once(',').unwrap_or((info, ""));
                let secs = head.split_whitespace().next().unwrap_or("");
                pending = Some((
                    parse_duration(secs, DurationUnit::Seconds),
                    display.to_owned(),
                ));
            } else if let Some(name) = rest.strip_prefix("PLAYLIST:") {
                let n = clean(name);
                if !n.is_empty() {
                    out.name = Some(n);
                }
            }
            continue;
        }
        // A location line: never opened. Its text only names the track when no EXTINF.
        let track = match pending.take() {
            Some((dur, display)) if !clean(&display).is_empty() => {
                line_to_track(&display).map(|mut t| {
                    t.duration_ms = dur;
                    t
                })
            }
            Some((dur, _)) => line_to_track(&name_from_location(line)).map(|mut t| {
                t.duration_ms = dur;
                t
            }),
            None => line_to_track(&name_from_location(line)),
        };
        match track {
            Some(t) => out.tracks.push(t),
            None => out.skipped += 1,
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extinf_wins_and_location_is_never_used_when_present() {
        let m = read(
            "#EXTM3U\n#PLAYLIST:Yol Müziği\n#EXTINF:215,Tarkan - Şımarık\nC:\\Music\\secret\\x.mp3\n\
             #EXTINF:-1,Only Title\nhttp://evil.example/a.mp3?token=1\n",
            &FormatLimits::default(),
        )
        .unwrap();
        assert_eq!(m.name.as_deref(), Some("Yol Müziği"));
        assert_eq!(m.tracks.len(), 2);
        assert_eq!(m.tracks[0].artists, ["Tarkan"]);
        assert_eq!(m.tracks[0].title, "Şımarık");
        assert_eq!(m.tracks[0].duration_ms, Some(215_000));
        assert_eq!(m.tracks[1].duration_ms, None);
        assert_eq!(m.tracks[1].title, "Only Title");
    }

    #[test]
    fn without_extinf_the_file_name_is_text() {
        let m = read(
            "../music/Daft_Punk%20-%20One_More_Time.flac\nfile:///C:/x/Sezen%20Aksu%20-%20Gollum.mp3\n\\\\srv\\share\\\n",
            &FormatLimits::default(),
        )
        .unwrap();
        assert_eq!(m.tracks.len(), 2);
        assert_eq!(m.tracks[0].artists, ["Daft Punk"]);
        assert_eq!(m.tracks[0].title, "One More Time");
        assert_eq!(m.tracks[1].artists, ["Sezen Aksu"]);
        assert_eq!(m.skipped, 1);
    }

    #[test]
    fn empty_display_falls_back_and_truncated_percent_is_safe() {
        let m = read("#EXTINF:100,\nfoo%2\nbar%", &FormatLimits::default()).unwrap();
        assert_eq!(m.tracks.len(), 2);
        assert_eq!(m.tracks[0].duration_ms, Some(100_000));
    }

    #[test]
    fn hash_in_a_local_file_name_is_kept_but_url_fragments_are_dropped() {
        let m = read(
            "music/AC#DC - Thunderstruck.mp3\nhttp://h.example/a/Queen%20-%20Bohemian.mp3?x=1#t=5\n",
            &FormatLimits::default(),
        )
        .unwrap();
        assert_eq!(m.tracks[0].artists, ["AC#DC"]);
        assert_eq!(m.tracks[0].title, "Thunderstruck");
        assert_eq!(m.tracks[1].artists, ["Queen"]);
        assert_eq!(m.tracks[1].title, "Bohemian");
    }

    #[test]
    fn lf_crlf_and_lone_cr_line_ends_read_the_same() {
        let body = [
            "#EXTM3U",
            "#EXTINF:100,A - One",
            "a.mp3",
            "#EXTINF:200,B - Two",
            "b.mp3",
        ];
        for sep in ["\n", "\r\n", "\r"] {
            let m = read(&body.join(sep), &FormatLimits::default()).unwrap();
            assert_eq!(m.tracks.len(), 2, "{sep:?}");
            assert_eq!(m.tracks[1].title, "Two");
            assert_eq!(m.tracks[1].duration_ms, Some(200_000));
        }
    }

    #[test]
    fn row_limit() {
        let lim = FormatLimits {
            max_rows: 2,
            ..FormatLimits::default()
        };
        assert!(read("a\nb\n", &lim).is_ok());
        assert!(read("a\nb\nc\n", &lim).is_err());
    }
}
