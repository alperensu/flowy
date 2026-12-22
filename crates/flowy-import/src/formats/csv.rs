//! CSV / tab-separated tables (Exportify, Apple Music text export, spreadsheets).
//! Own RFC 4180 reader (quotes, doubled quotes, newlines inside quotes), delimiter picked
//! from the header line, columns found by header name so order and extra columns do not
//! matter.

use super::decode::{DurationUnit, clean, parse_duration};
use super::{FileError, FormatLimits};
use crate::types::{MAX_ARTISTS, SourceKind, SourceTrack};

/// A quoted field longer than this is treated as a runaway quote, not data.
const MAX_FIELD_RAW_CHARS: usize = 64 * 1024;
/// Characters of a field kept (rest is dropped while reading).
const KEEP_FIELD_CHARS: usize = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Title,
    Artist,
    AlbumArtist,
    Album,
    Duration(DurationUnit),
    Uri,
}

fn role_of(header: &str) -> Option<Role> {
    let h = header
        .trim()
        .trim_start_matches('\u{FEFF}')
        .to_lowercase()
        .replace('_', " ");
    Some(match h.as_str() {
        "track name" | "name" | "title" | "song" | "song name" | "track" | "track title"
        | "song title" => Role::Title,
        "artist name(s)" | "artist name" | "artist names" | "artists" | "artist" | "performer"
        | "track artist" => Role::Artist,
        "album artist name(s)" | "album artist" | "album artist name" => Role::AlbumArtist,
        "album name" | "album" | "album title" => Role::Album,
        "duration (ms)" | "duration ms" | "track duration (ms)" => {
            Role::Duration(DurationUnit::Millis)
        }
        "duration" | "time" | "length" | "total time" | "track length" => {
            Role::Duration(DurationUnit::Auto)
        }
        "track uri" | "spotify uri" | "uri" | "spotify id" | "track id" => Role::Uri,
        _ => return None,
    })
}

/// Delimiter of the first non-empty line (counted outside quotes).
fn detect_delimiter(text: &str) -> char {
    let mut counts = [0usize; 3];
    let mut in_quotes = false;
    for c in text.chars().take(8192) {
        match c {
            '"' => in_quotes = !in_quotes,
            '\n' | '\r' if !in_quotes => {
                if counts.iter().any(|&n| n > 0) {
                    break;
                }
            }
            ',' if !in_quotes => counts[0] += 1,
            ';' if !in_quotes => counts[1] += 1,
            '\t' if !in_quotes => counts[2] += 1,
            _ => {}
        }
    }
    // Tab wins ties with anything (Apple's export); comma wins over semicolon.
    let [comma, semi, tab] = counts;
    if tab > 0 && tab >= comma && tab >= semi {
        '\t'
    } else if semi > comma {
        ';'
    } else {
        ','
    }
}

/// Splits `text` into records. Errors on too many records or a runaway quoted field.
fn records(text: &str, delim: char, max_records: usize) -> Result<Vec<Vec<String>>, FileError> {
    let mut out: Vec<Vec<String>> = Vec::new();
    let mut record: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut field_chars = 0usize;
    let mut raw_chars = 0usize;
    let mut in_quotes = false;
    let mut at_field_start = true;
    let mut chars = text.chars().peekable();
    let push_char = |field: &mut String, field_chars: &mut usize, c: char| {
        if *field_chars < KEEP_FIELD_CHARS {
            field.push(c);
            *field_chars += 1;
        }
    };
    let finish_record = |out: &mut Vec<Vec<String>>,
                         record: &mut Vec<String>,
                         field: &mut String|
     -> Result<(), FileError> {
        record.push(std::mem::take(field));
        let blank = record.len() == 1 && record[0].trim().is_empty();
        if !blank {
            if out.len() >= max_records {
                return Err(FileError::TooComplex);
            }
            out.push(std::mem::take(record));
        } else {
            record.clear();
        }
        Ok(())
    };
    while let Some(c) = chars.next() {
        raw_chars += 1;
        if in_quotes {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    push_char(&mut field, &mut field_chars, '"');
                } else {
                    in_quotes = false;
                    raw_chars = 0;
                }
            } else {
                if raw_chars > MAX_FIELD_RAW_CHARS {
                    return Err(FileError::Malformed);
                }
                push_char(&mut field, &mut field_chars, c);
            }
            continue;
        }
        match c {
            '"' if at_field_start => {
                in_quotes = true;
                at_field_start = false;
                raw_chars = 0;
            }
            c if c == delim => {
                record.push(std::mem::take(&mut field));
                field_chars = 0;
                at_field_start = true;
                raw_chars = 0;
            }
            '\r' | '\n' => {
                if c == '\r' && chars.peek() == Some(&'\n') {
                    chars.next();
                }
                finish_record(&mut out, &mut record, &mut field)?;
                field_chars = 0;
                at_field_start = true;
                raw_chars = 0;
            }
            _ => {
                at_field_start = false;
                if raw_chars > MAX_FIELD_RAW_CHARS {
                    return Err(FileError::Malformed);
                }
                push_char(&mut field, &mut field_chars, c);
            }
        }
    }
    if in_quotes || !field.is_empty() || !record.is_empty() {
        finish_record(&mut out, &mut record, &mut field)?;
    }
    Ok(out)
}

struct Columns {
    title: usize,
    artist: Option<usize>,
    album: Option<usize>,
    duration: Option<(usize, DurationUnit)>,
    uri: Option<usize>,
}

fn columns(header: &[String]) -> Option<Columns> {
    let mut title = None;
    let mut artist = None;
    let mut album_artist = None;
    let mut album = None;
    let mut duration = None;
    let mut uri = None;
    for (i, h) in header.iter().enumerate() {
        match role_of(h) {
            Some(Role::Title) if title.is_none() => title = Some(i),
            Some(Role::Artist) if artist.is_none() => artist = Some(i),
            Some(Role::AlbumArtist) if album_artist.is_none() => album_artist = Some(i),
            Some(Role::Album) if album.is_none() => album = Some(i),
            // A millisecond column beats a vague one.
            Some(Role::Duration(u))
                if duration.is_none_or(|(_, old)| {
                    old != DurationUnit::Millis && u == DurationUnit::Millis
                }) =>
            {
                duration = Some((i, u))
            }
            Some(Role::Uri) if uri.is_none() => uri = Some(i),
            _ => {}
        }
    }
    Some(Columns {
        title: title?,
        artist: artist.or(album_artist),
        album,
        duration,
        uri,
    })
}

/// A Spotify track id: 22 base-62 characters. Only ever used as a label.
fn spotify_track_id(s: &str) -> Option<String> {
    let s = s.trim();
    let id = s
        .strip_prefix("spotify:track:")
        .or_else(|| s.strip_prefix("https://open.spotify.com/track/"))
        .unwrap_or(s);
    let id = id.split(['?', '/', '#']).next()?;
    (id.len() == 22 && id.bytes().all(|b| b.is_ascii_alphanumeric())).then(|| id.to_owned())
}

/// Reads a table. `Ok(None)`: no recognisable header row (not a table).
pub(super) fn read_table(
    text: &str,
    limits: &FormatLimits,
) -> Result<Option<(SourceKind, Vec<SourceTrack>, usize)>, FileError> {
    let delim = detect_delimiter(text);
    let rows = records(text, delim, limits.max_rows)?;
    let Some(header) = rows.first() else {
        return Ok(None);
    };
    let Some(cols) = columns(header) else {
        return Ok(None);
    };
    let exportify = cols.uri.is_some_and(|u| {
        header[u].to_lowercase().contains("uri")
            && rows
                .iter()
                .skip(1)
                .take(5)
                .any(|r| r.get(u).is_some_and(|v| v.contains("spotify:")))
    });
    let mut tracks = Vec::new();
    let mut skipped = 0usize;
    for row in rows.iter().skip(1) {
        let title = row.get(cols.title).map(|s| clean(s)).unwrap_or_default();
        if title.is_empty() {
            skipped += 1;
            continue;
        }
        let artists: Vec<String> = cols
            .artist
            .and_then(|i| row.get(i))
            .map(|s| {
                s.split(';')
                    .map(clean)
                    .filter(|a| !a.is_empty())
                    .take(MAX_ARTISTS)
                    .collect()
            })
            .unwrap_or_default();
        let album = cols
            .album
            .and_then(|i| row.get(i))
            .map(|s| clean(s))
            .filter(|a| !a.is_empty());
        let duration_ms = cols
            .duration
            .and_then(|(i, unit)| row.get(i).and_then(|s| parse_duration(s, unit)));
        let spotify_id = cols
            .uri
            .and_then(|i| row.get(i))
            .and_then(|s| spotify_track_id(s));
        tracks.push(SourceTrack {
            title,
            artists,
            album,
            duration_ms,
            isrc: None,
            spotify_id,
        });
    }
    let kind = if exportify {
        SourceKind::ExportifyCsv
    } else {
        SourceKind::CsvFile
    };
    Ok(Some((kind, tracks, skipped)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lim() -> FormatLimits {
        FormatLimits::default()
    }

    const ID: &str = "4uLU6hMCjMI75M1A2tKUQC";

    #[test]
    fn exportify_header_any_order_and_extra_columns() {
        let csv = format!(
            "\u{FEFF}Track URI,Track Name,Album Name,Artist Name(s),Release Date,Duration (ms),Popularity\n\
             spotify:track:{ID},\"Hello, World\",Alb,Artist A;Artist B,2020-01-01,215000,50\n\
             spotify:track:{ID},Second,,Solo,2021,60000,1\n"
        );
        let (kind, t, skipped) = read_table(&csv, &lim()).unwrap().unwrap();
        assert_eq!(kind, SourceKind::ExportifyCsv);
        assert_eq!(skipped, 0);
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].title, "Hello, World");
        assert_eq!(t[0].artists, ["Artist A", "Artist B"]);
        assert_eq!(t[0].album.as_deref(), Some("Alb"));
        assert_eq!(t[0].duration_ms, Some(215_000));
        assert_eq!(t[0].spotify_id.as_deref(), Some(ID));
        assert_eq!(t[1].album, None);
    }

    #[test]
    fn semicolon_and_tab_and_quoted_multiline_fields() {
        let semi = "Title;Artist;Time\nA;B;3:30\n\"Multi\nline\";C;\n";
        let (kind, t, _) = read_table(semi, &lim()).unwrap().unwrap();
        assert_eq!(kind, SourceKind::CsvFile);
        assert_eq!(t[0].duration_ms, Some(210_000));
        assert_eq!(t[1].title, "Multi line");
        let tab = "Name\tArtist\tAlbum\tTime\r\nSong\tBand\tLP\t4:01\r\n";
        let (_, t, _) = read_table(tab, &lim()).unwrap().unwrap();
        assert_eq!(
            (t[0].title.as_str(), t[0].duration_ms),
            ("Song", Some(241_000))
        );
        let esc = "title,artist\n\"He said \"\"hi\"\"\",X\n";
        let (_, t, _) = read_table(esc, &lim()).unwrap().unwrap();
        assert_eq!(t[0].title, "He said \"hi\"");
    }

    #[test]
    fn lone_cr_line_ends_and_blank_rows_and_missing_title() {
        let csv = "title,artist\r\rA,B\r,C\r\rD,E";
        let (_, t, skipped) = read_table(csv, &lim()).unwrap().unwrap();
        assert_eq!(t.len(), 2);
        assert_eq!(skipped, 1);
    }

    #[test]
    fn unrecognised_header_is_none_not_error() {
        assert!(read_table("a,b,c\n1,2,3\n", &lim()).unwrap().is_none());
        assert!(read_table("", &lim()).unwrap().is_none());
    }

    #[test]
    fn limits_and_runaway_quote() {
        let mut csv = String::from("title,artist\n");
        for i in 0..50 {
            csv.push_str(&format!("s{i},a\n"));
        }
        let small = FormatLimits {
            max_rows: 10,
            ..FormatLimits::default()
        };
        assert_eq!(read_table(&csv, &small), Err(FileError::TooComplex));
        let runaway = format!("title,artist\n\"{}", "x".repeat(MAX_FIELD_RAW_CHARS + 10));
        assert_eq!(read_table(&runaway, &lim()), Err(FileError::Malformed));
        // Unterminated short quote: no panic, the rest is one field.
        assert!(read_table("title,artist\n\"abc,def\nghi", &lim()).is_ok());
    }

    #[test]
    fn long_fields_are_capped_and_bad_uri_ignored() {
        let csv = format!(
            "title,artist,track uri\n{},a,spotify:track:short\n",
            "t".repeat(5000)
        );
        let (_, t, _) = read_table(&csv, &lim()).unwrap().unwrap();
        assert_eq!(t[0].title.chars().count(), 300);
        assert_eq!(t[0].spotify_id, None);
    }

    #[test]
    fn garbage_never_panics() {
        for s in [
            "\"",
            "\"\"\"",
            ",,,,\n,,,",
            "title\n\"",
            "\u{FEFF}",
            "name,\u{0}\n\u{0},x",
        ] {
            let _ = read_table(s, &lim());
        }
    }
}
