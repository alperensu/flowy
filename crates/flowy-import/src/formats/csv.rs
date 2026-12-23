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

/// Scans `text` into records and hands each one to `on_record`; nothing else is kept, so
/// memory stays small whatever the file looks like. A record keeps at most `max_cols`
/// fields (the rest are dropped while scanning: a line of a million commas allocates
/// nothing), a field at most [`KEEP_FIELD_CHARS`] characters. Errors: too many records
/// (`max_records`), a runaway quoted field or a quote that is never closed.
fn scan_records(
    text: &str,
    delim: char,
    max_records: usize,
    max_cols: usize,
    mut on_record: impl FnMut(Vec<String>) -> Result<(), FileError>,
) -> Result<(), FileError> {
    let mut count = 0usize;
    let mut record: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut field_chars = 0usize;
    let mut raw_chars = 0usize;
    let mut in_quotes = false;
    let mut at_field_start = true;
    // Fields beyond `max_cols` are read (to find the end) but not stored.
    let mut keep = true;
    let mut chars = text.chars().peekable();
    let push_char = |field: &mut String, field_chars: &mut usize, keep: bool, c: char| {
        if keep && *field_chars < KEEP_FIELD_CHARS {
            field.push(c);
            *field_chars += 1;
        }
    };
    let mut finish =
        |record: &mut Vec<String>, field: &mut String, keep: bool| -> Result<(), FileError> {
            if keep {
                record.push(std::mem::take(field));
            }
            let blank = record.len() == 1 && record[0].trim().is_empty();
            if blank {
                record.clear();
                return Ok(());
            }
            count += 1;
            if count > max_records {
                return Err(FileError::TooComplex);
            }
            on_record(std::mem::take(record))
        };
    while let Some(c) = chars.next() {
        raw_chars += 1;
        if in_quotes {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    push_char(&mut field, &mut field_chars, keep, '"');
                } else {
                    in_quotes = false;
                    raw_chars = 0;
                }
            } else {
                if raw_chars > MAX_FIELD_RAW_CHARS {
                    return Err(FileError::Malformed);
                }
                push_char(&mut field, &mut field_chars, keep, c);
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
                if keep {
                    record.push(std::mem::take(&mut field));
                }
                field.clear();
                keep = record.len() < max_cols;
                field_chars = 0;
                at_field_start = true;
                raw_chars = 0;
            }
            '\r' | '\n' => {
                if c == '\r' && chars.peek() == Some(&'\n') {
                    chars.next();
                }
                finish(&mut record, &mut field, keep)?;
                field.clear();
                keep = true;
                field_chars = 0;
                at_field_start = true;
                raw_chars = 0;
            }
            _ => {
                at_field_start = false;
                if raw_chars > MAX_FIELD_RAW_CHARS {
                    return Err(FileError::Malformed);
                }
                push_char(&mut field, &mut field_chars, keep, c);
            }
        }
    }
    if in_quotes {
        // A quote that never closes swallows every later line into one field: not a table.
        return Err(FileError::Malformed);
    }
    if !field.is_empty() || !record.is_empty() {
        finish(&mut record, &mut field, keep)?;
    }
    Ok(())
}

impl Columns {
    /// A header that names more than a title column is a table, not a text list.
    fn has_evidence(&self) -> bool {
        self.artist.is_some()
            || self.album.is_some()
            || self.duration.is_some()
            || self.uri.is_some()
    }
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

/// Reads a table. `Ok(None)`: no recognisable header row (not a table). `hint`: the file
/// is called `.csv` / `.tsv`, which alone is enough evidence for a one-column table; for
/// anything else a header with only a title column is just a text list ("Name", "Iris").
pub(super) fn read_table(
    text: &str,
    limits: &FormatLimits,
    hint: bool,
) -> Result<Option<(SourceKind, Vec<SourceTrack>, usize)>, FileError> {
    let delim = detect_delimiter(text);
    let mut cols: Option<Columns> = None;
    let mut not_a_table = false;
    let mut header_uri = false;
    let mut spotify_uri_seen = false;
    let mut data_rows = 0usize;
    let mut tracks = Vec::new();
    let mut skipped = 0usize;
    let scanned = scan_records(text, delim, limits.max_rows, limits.max_columns, |row| {
        let Some(cols) = cols.as_ref() else {
            // First record: the header.
            match columns(&row) {
                Some(c) if c.has_evidence() || hint => {
                    header_uri = c.uri.is_some_and(|u| row[u].to_lowercase().contains("uri"));
                    cols = Some(c);
                }
                _ => {
                    not_a_table = true;
                    return Err(FileError::Unrecognized);
                }
            }
            return Ok(());
        };
        data_rows += 1;
        if data_rows <= 5
            && cols
                .uri
                .is_some_and(|u| row.get(u).is_some_and(|v| v.contains("spotify:")))
        {
            spotify_uri_seen = true;
        }
        let title = row.get(cols.title).map(|s| clean(s)).unwrap_or_default();
        if title.is_empty() {
            skipped += 1;
            return Ok(());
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
        Ok(())
    });
    match scanned {
        Err(FileError::Unrecognized) if not_a_table => return Ok(None),
        // A quote left open before any header was recognised: a text list whose first line
        // starts with a quote mark, not a broken table.
        Err(FileError::Malformed) if cols.is_none() && !hint => return Ok(None),
        Err(e) => return Err(e),
        Ok(()) => {}
    }
    if cols.is_none() {
        return Ok(None);
    }
    let kind = if header_uri && spotify_uri_seen {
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
        let (kind, t, skipped) = read_table(&csv, &lim(), false).unwrap().unwrap();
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
        let (kind, t, _) = read_table(semi, &lim(), false).unwrap().unwrap();
        assert_eq!(kind, SourceKind::CsvFile);
        assert_eq!(t[0].duration_ms, Some(210_000));
        assert_eq!(t[1].title, "Multi line");
        let tab = "Name\tArtist\tAlbum\tTime\r\nSong\tBand\tLP\t4:01\r\n";
        let (_, t, _) = read_table(tab, &lim(), false).unwrap().unwrap();
        assert_eq!(
            (t[0].title.as_str(), t[0].duration_ms),
            ("Song", Some(241_000))
        );
        let esc = "title,artist\n\"He said \"\"hi\"\"\",X\n";
        let (_, t, _) = read_table(esc, &lim(), false).unwrap().unwrap();
        assert_eq!(t[0].title, "He said \"hi\"");
    }

    #[test]
    fn lone_cr_line_ends_and_blank_rows_and_missing_title() {
        let csv = "title,artist\r\rA,B\r,C\r\rD,E";
        let (_, t, skipped) = read_table(csv, &lim(), false).unwrap().unwrap();
        assert_eq!(t.len(), 2);
        assert_eq!(skipped, 1);
    }

    #[test]
    fn unrecognised_header_is_none_not_error() {
        assert!(
            read_table("a,b,c\n1,2,3\n", &lim(), false)
                .unwrap()
                .is_none()
        );
        assert!(read_table("", &lim(), false).unwrap().is_none());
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
        assert_eq!(read_table(&csv, &small, false), Err(FileError::TooComplex));
        let runaway = format!("title,artist\n\"{}", "x".repeat(MAX_FIELD_RAW_CHARS + 10));
        assert_eq!(
            read_table(&runaway, &lim(), false),
            Err(FileError::Malformed)
        );
        // A quote that never closes would swallow every later line into one song.
        assert_eq!(
            read_table("title,artist\n\"abc,def\nghi\nnext,song\n", &lim(), false),
            Err(FileError::Malformed)
        );
    }

    #[test]
    fn long_fields_are_capped_and_bad_uri_ignored() {
        let csv = format!(
            "title,artist,track uri\n{},a,spotify:track:short\n",
            "t".repeat(5000)
        );
        let (_, t, _) = read_table(&csv, &lim(), false).unwrap().unwrap();
        assert_eq!(t[0].title.chars().count(), 300);
        assert_eq!(t[0].spotify_id, None);
    }

    #[test]
    fn one_title_header_is_evidence_only_with_a_table_extension() {
        // Two songs called "Name" and "Iris" are a text list, not a table with a header.
        assert!(read_table("Name\nIris\n", &lim(), false).unwrap().is_none());
        let (_, t, _) = read_table("Name\nIris\n", &lim(), true).unwrap().unwrap();
        assert_eq!(t.len(), 1);
        // A real header names more than a title.
        let (_, t, _) = read_table("Name,Artist\nIris,Goo Goo Dolls\n", &lim(), false)
            .unwrap()
            .unwrap();
        assert_eq!(t[0].title, "Iris");
    }

    #[test]
    fn a_line_of_millions_of_commas_allocates_nothing_per_field() {
        // 8 million delimiters on one line: the old reader made one String per field.
        let mut csv = String::from("title,artist\nSong,Band\n");
        csv.push_str(&",".repeat(8_000_000));
        csv.push('\n');
        let lim = FormatLimits::default();
        let mut widest = 0usize;
        let delim = detect_delimiter(&csv);
        scan_records(&csv, delim, lim.max_rows, lim.max_columns, |r| {
            widest = widest.max(r.len());
            Ok(())
        })
        .unwrap();
        assert!(widest <= lim.max_columns, "record of {widest} fields kept");
        let (_, t, _) = read_table(&csv, &lim, false).unwrap().unwrap();
        assert_eq!(t.len(), 1);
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
            let _ = read_table(s, &lim(), false);
        }
    }

    #[test]
    fn an_open_quote_before_any_header_is_a_text_list_not_a_broken_table() {
        let text = "\"Don't Stop - Queen\nBohemian Rhapsody - Queen\n";
        assert_eq!(read_table(text, &lim(), false), Ok(None));
        // A file called .csv is still a broken table.
        assert_eq!(read_table(text, &lim(), true), Err(FileError::Malformed));
    }
}
