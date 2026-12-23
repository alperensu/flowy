//! Plain text lists: one song per line, "artist - title" (the matcher also tries the
//! swapped reading, see [`crate::types::SourceKind::either_order`]).

use super::FormatLimits;
use super::decode::clean;
use crate::types::SourceTrack;

/// Separators between the two halves of a line, tried in this order.
const SEPARATORS: [&str; 6] = [" - ", " – ", " — ", " ― ", "\t", " | "];

/// Strips list numbering and bullets: "12. ", "3) ", "- ", "• ".
fn strip_marker(line: &str) -> &str {
    let t = line.trim_start();
    for b in ["•", "*", "-", "–", "·"] {
        if let Some(rest) = t.strip_prefix(b)
            && rest.starts_with(char::is_whitespace)
        {
            return rest.trim_start();
        }
    }
    let digits = t.bytes().take_while(u8::is_ascii_digit).count();
    if (1..=4).contains(&digits)
        && let Some(rest) = t[digits..].strip_prefix(['.', ')'])
        && rest.starts_with(char::is_whitespace)
    {
        return rest.trim_start();
    }
    t
}

/// "Artist - Title" (first order) to a track; a line without separator is a title only.
pub(super) fn line_to_track(line: &str) -> Option<SourceTrack> {
    let line = strip_marker(line);
    let (artist, title) = SEPARATORS
        .iter()
        .find_map(|sep| line.split_once(sep))
        .map(|(a, t)| (clean(a), clean(t)))
        .unwrap_or_else(|| (String::new(), clean(line)));
    let (artist, title) = if title.is_empty() {
        (String::new(), artist)
    } else {
        (artist, title)
    };
    if title.is_empty() || !title.chars().any(char::is_alphanumeric) {
        return None;
    }
    Some(SourceTrack {
        title,
        artists: if artist.is_empty() {
            vec![]
        } else {
            vec![artist]
        },
        album: None,
        duration_ms: None,
        isrc: None,
        spotify_id: None,
    })
}

/// Reads the lines of `text`; returns tracks and the count of skipped lines.
pub(super) fn read_lines(
    text: &str,
    limits: &FormatLimits,
) -> Result<(Vec<SourceTrack>, usize), super::FileError> {
    let mut tracks = Vec::new();
    let mut skipped = 0usize;
    let mut lines = 0usize;
    for line in super::split_lines(text) {
        if line.trim().is_empty() {
            continue;
        }
        lines += 1;
        if lines > limits.max_rows {
            return Err(super::FileError::TooComplex);
        }
        if line.len() > limits.max_line_bytes {
            skipped += 1;
            continue;
        }
        match line_to_track(line) {
            Some(t) => tracks.push(t),
            None => skipped += 1,
        }
    }
    Ok((tracks, skipped))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_with_markers_and_separators() {
        let t = line_to_track("12. Tarkan - Şımarık").unwrap();
        assert_eq!(
            (t.artists.as_slice(), t.title.as_str()),
            (&["Tarkan".to_owned()][..], "Şımarık")
        );
        let t = line_to_track("• Daft Punk – Around the World").unwrap();
        assert_eq!(t.title, "Around the World");
        let t = line_to_track("Just a title").unwrap();
        assert!(t.artists.is_empty());
        // A hyphen inside a word is not a separator.
        let t = line_to_track("Jay-Z - 99 Problems").unwrap();
        assert_eq!(t.artists, ["Jay-Z"]);
        assert!(line_to_track("-----").is_none());
        assert!(line_to_track("   ").is_none());
        // Only an artist before the separator and nothing after.
        let t = line_to_track("Solo - ").unwrap();
        assert_eq!(t.title, "Solo");
    }

    #[test]
    fn lone_cr_and_crlf_line_ends() {
        for sep in ["\n", "\r\n", "\r"] {
            let text = ["A - One", "B - Two", "C - Three"].join(sep);
            let (t, skipped) = read_lines(&text, &FormatLimits::default()).unwrap();
            assert_eq!((t.len(), skipped), (3, 0), "{sep:?}");
            assert_eq!(t[2].title, "Three");
        }
    }

    #[test]
    fn row_limit_and_long_lines() {
        let lim = FormatLimits {
            max_rows: 3,
            max_line_bytes: 20,
            ..FormatLimits::default()
        };
        assert!(read_lines("a - b\nc - d\ne - f\n", &lim).is_ok());
        assert_eq!(
            read_lines("a - b\nc - d\ne - f\ng - h\n", &lim),
            Err(super::super::FileError::TooComplex)
        );
        let (t, skipped) = read_lines(&format!("a - b\n{}\n", "x".repeat(50)), &lim).unwrap();
        assert_eq!((t.len(), skipped), (1, 1));
    }
}
