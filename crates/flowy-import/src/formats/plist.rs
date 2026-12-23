//! Apple Music / iTunes library XML (property list). Streaming, with hard limits:
//!
//! * the DOCTYPE of real files (`<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN"
//!   "http://www.apple.com/DTDs/PropertyList-1.0.dtd">`) is accepted and ignored: nothing
//!   is ever fetched; a DOCTYPE with an internal subset (`[ ... ]`, `<!ENTITY>`) is rejected;
//! * only the five predefined entities and numeric character references are resolved; any
//!   other `&name;` is rejected, never expanded;
//! * nesting depth, text node size, track, playlist and item counts are limited;
//! * `Location` and every other field that is not needed are skipped, never opened.

use std::collections::{HashMap, HashSet};
use std::io::{self, BufRead, Read};
use std::sync::atomic::{AtomicBool, Ordering};

use quick_xml::Reader;
use quick_xml::events::Event;

use super::decode::clean;
use super::{FileError, FormatLimits};
use crate::spotify_export::PlaylistForMatching;
use crate::types::{MAX_ARTISTS, SourceTrack};

/// Longest single text node kept (bytes); a longer one is a malformed/hostile file.
const MAX_TEXT_BYTES: usize = 64 * 1024;

/// Most bytes one XML event (text, tag, CDATA, comment, processing instruction, DOCTYPE)
/// may take from the source: [`MAX_TEXT_BYTES`] and slack for the markup around it.
const MAX_EVENT_BYTES: usize = MAX_TEXT_BYTES + 8 * 1024;

/// Bounds the memory of one XML event. quick-xml gathers a whole event before the walker
/// sees it, and which byte ends an event depends on its kind (`<` and `>` are plain data in
/// a comment or CDATA), so the bytes are not looked at: the walker gives each event a budget
/// ([`Guard::next_event`]) and the source refuses to hand out more than what is left of it.
/// This also holds for a source that offers the whole document as one slice.
struct Guard<R> {
    inner: R,
    left: usize,
    tripped: bool,
}

impl<R> Guard<R> {
    fn new(inner: R) -> Self {
        Guard {
            inner,
            left: MAX_EVENT_BYTES,
            tripped: false,
        }
    }

    fn next_event(&mut self) {
        self.left = MAX_EVENT_BYTES;
    }
}

impl<R: BufRead> Read for Guard<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let b = self.fill_buf()?;
        let n = b.len().min(out.len());
        out[..n].copy_from_slice(&b[..n]);
        self.consume(n);
        Ok(n)
    }
}

impl<R: BufRead> BufRead for Guard<R> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        let left = self.left;
        let buf = self.inner.fill_buf()?;
        if left == 0 && !buf.is_empty() {
            self.tripped = true;
            return Err(io::Error::other("xml event too long"));
        }
        Ok(&buf[..buf.len().min(left)])
    }

    fn consume(&mut self, amt: usize) {
        self.left = self.left.saturating_sub(amt);
        self.inner.consume(amt);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scalar {
    Key,
    Str,
    Int,
    True,
    False,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    None,
    Tracks,
    Playlists,
}

/// What the walker is collecting for the current record.
#[derive(Default)]
struct TrackAcc {
    id: Option<i64>,
    name: String,
    artist: String,
    album: String,
    total_ms: Option<u64>,
    non_audio: bool,
}

#[derive(Default)]
struct ListAcc {
    name: String,
    builtin: bool,
    refs: Vec<i64>,
}

struct Frame {
    dict: bool,
    key: Option<String>,
}

struct Walker<'a> {
    limits: &'a FormatLimits,
    frames: Vec<Frame>,
    section: Section,
    track: Option<TrackAcc>,
    track_key: Option<i64>,
    list: Option<ListAcc>,
    in_items: bool,
    tracks: HashMap<i64, SourceTrack>,
    lists: Vec<ListAcc>,
    refs_total: usize,
    non_audio: usize,
    dropped_lists: usize,
    truncated_tracks: bool,
}

impl<'a> Walker<'a> {
    fn new(limits: &'a FormatLimits) -> Self {
        Walker {
            limits,
            frames: Vec::new(),
            section: Section::None,
            track: None,
            track_key: None,
            list: None,
            in_items: false,
            tracks: HashMap::new(),
            lists: Vec::new(),
            refs_total: 0,
            non_audio: 0,
            dropped_lists: 0,
            truncated_tracks: false,
        }
    }

    fn cur_key(&self) -> Option<&str> {
        self.frames.last().and_then(|f| f.key.as_deref())
    }

    /// A container (dict/array) opens.
    fn open(&mut self, dict: bool) -> Result<(), FileError> {
        if self.frames.len() >= self.limits.max_depth {
            return Err(FileError::TooComplex);
        }
        let depth = self.frames.len();
        match (depth, self.section) {
            // Root dict's values: the two sections we read.
            (1, _) => {
                self.section = match self.cur_key() {
                    Some("Tracks") if dict => Section::Tracks,
                    Some("Playlists") if !dict => Section::Playlists,
                    _ => Section::None,
                };
            }
            // One track record: `<key>123</key><dict>`.
            (2, Section::Tracks) if dict => {
                self.track_key = self.cur_key().and_then(|k| k.trim().parse().ok());
                self.track = Some(TrackAcc::default());
            }
            // One playlist record.
            (2, Section::Playlists) if dict => {
                self.list = Some(ListAcc::default());
                self.in_items = false;
            }
            (3, Section::Playlists) if !dict && self.cur_key() == Some("Playlist Items") => {
                self.in_items = true;
            }
            _ => {}
        }
        self.frames.push(Frame { dict, key: None });
        Ok(())
    }

    fn close(&mut self) {
        self.frames.pop();
        let depth = self.frames.len();
        match (depth, self.section) {
            (1, _) => self.section = Section::None,
            (2, Section::Tracks) => {
                if let Some(acc) = self.track.take() {
                    self.finish_track(acc);
                }
                self.track_key = None;
            }
            (2, Section::Playlists) => {
                if let Some(list) = self.list.take() {
                    if list.builtin {
                    } else if self.lists.len() >= self.limits.max_playlists {
                        self.dropped_lists += 1;
                    } else {
                        self.lists.push(list);
                    }
                }
            }
            (3, Section::Playlists) => self.in_items = false,
            _ => {}
        }
        // A value (the container) ended: forget its key in the parent dict.
        if let Some(f) = self.frames.last_mut() {
            f.key = None;
        }
    }

    fn finish_track(&mut self, acc: TrackAcc) {
        let Some(id) = acc.id.or(self.track_key) else {
            return;
        };
        if acc.non_audio {
            self.non_audio += 1;
            return;
        }
        let title = clean(&acc.name);
        if title.is_empty() {
            return;
        }
        if self.tracks.len() >= self.limits.max_library_tracks {
            self.truncated_tracks = true;
            return;
        }
        let artist = clean(&acc.artist);
        let album = clean(&acc.album);
        self.tracks.insert(
            id,
            SourceTrack {
                title,
                artists: if artist.is_empty() {
                    vec![]
                } else {
                    vec![artist].into_iter().take(MAX_ARTISTS).collect()
                },
                album: (!album.is_empty()).then_some(album),
                duration_ms: acc.total_ms.filter(|&ms| ms > 0 && ms <= 100 * 3600 * 1000),
                isrc: None,
                spotify_id: None,
            },
        );
    }

    /// A scalar element ended.
    fn scalar(&mut self, kind: Scalar, text: String) -> Result<(), FileError> {
        if self.frames.is_empty() {
            return Ok(());
        }
        let dict = self.frames.last().is_some_and(|f| f.dict);
        if kind == Scalar::Key {
            if dict && let Some(f) = self.frames.last_mut() {
                f.key = Some(text);
            }
            return Ok(());
        }
        let depth = self.frames.len();
        if dict {
            let key = self.cur_key().map(str::to_owned);
            if let Some(key) = key.as_deref() {
                match (depth, self.section) {
                    (3, Section::Tracks) => {
                        if let Some(acc) = self.track.as_mut() {
                            match (key, kind) {
                                ("Name", Scalar::Str) => acc.name = text,
                                ("Artist", Scalar::Str) => acc.artist = text,
                                ("Album Artist", Scalar::Str) if acc.artist.is_empty() => {
                                    acc.artist = text
                                }
                                ("Album", Scalar::Str) => acc.album = text,
                                ("Total Time", Scalar::Int) => acc.total_ms = text.parse().ok(),
                                ("Track ID", Scalar::Int) => acc.id = text.parse().ok(),
                                (
                                    "Podcast" | "Movie" | "TV Show" | "Audiobook" | "Music Video"
                                    | "Has Video",
                                    Scalar::True,
                                ) => acc.non_audio = true,
                                ("Kind", Scalar::Str) => {
                                    let k = text.to_lowercase();
                                    if ["video", "podcast", "book", "pdf"]
                                        .iter()
                                        .any(|w| k.contains(w))
                                    {
                                        acc.non_audio = true;
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    (3, Section::Playlists) => {
                        if let Some(list) = self.list.as_mut() {
                            match (key, kind) {
                                ("Name", Scalar::Str) => list.name = text,
                                ("Master" | "Folder", Scalar::True) => list.builtin = true,
                                // Library, Music, Podcasts, Downloaded, ...: built-in lists.
                                ("Distinguished Kind", Scalar::Int) => list.builtin = true,
                                _ => {}
                            }
                        }
                    }
                    (5, Section::Playlists) if self.in_items && key == "Track ID" => {
                        if let (Some(list), Scalar::Int, Ok(id)) =
                            (self.list.as_mut(), kind, text.parse::<i64>())
                        {
                            if self.refs_total >= self.limits.max_playlist_refs {
                                return Err(FileError::TooComplex);
                            }
                            self.refs_total += 1;
                            list.refs.push(id);
                        }
                    }
                    _ => {}
                }
            }
            if let Some(f) = self.frames.last_mut() {
                f.key = None;
            }
        }
        Ok(())
    }
}

fn scalar_of(name: &[u8]) -> Option<Scalar> {
    Some(match name {
        b"key" => Scalar::Key,
        b"string" => Scalar::Str,
        b"integer" => Scalar::Int,
        b"true" => Scalar::True,
        b"false" => Scalar::False,
        b"real" | b"date" | b"data" => Scalar::Other,
        _ => return None,
    })
}

/// Result of reading a library: playlists and counts for warnings.
pub(super) struct Library {
    pub lists: Vec<PlaylistForMatching>,
    /// References to a song already in the same list (merged while building the lists).
    pub merged: usize,
    pub non_audio: usize,
    pub dropped_lists: usize,
    pub truncated_lists: Vec<(String, usize)>,
    pub library_truncated: bool,
}

pub(super) fn read<R: BufRead>(
    src: R,
    limits: &FormatLimits,
    cancel: &AtomicBool,
) -> Result<Library, FileError> {
    let mut reader = Reader::from_reader(Guard::new(src));
    {
        let cfg = reader.config_mut();
        cfg.trim_text(false);
        cfg.check_end_names = true;
    }
    let mut w = Walker::new(limits);
    let mut buf = Vec::new();
    let mut text = String::new();
    // The scalar element currently open and whether we are inside the root `<plist>`.
    let mut scalar: Option<Scalar> = None;
    let mut seen_plist = false;
    let mut container_depth = 0usize;
    // Every open element counts (the root, nested `<plist>`, scalars), not only containers.
    let mut xml_depth = 0usize;
    let mut events = 0u64;
    loop {
        events += 1;
        if events.is_multiple_of(4096) && cancel.load(Ordering::Relaxed) {
            return Err(FileError::Cancelled);
        }
        buf.clear();
        reader.get_mut().next_event();
        let ev = match reader.read_event_into(&mut buf) {
            Ok(ev) => ev,
            Err(_) if reader.get_ref().tripped => return Err(FileError::TooComplex),
            Err(_) => return Err(FileError::Malformed),
        };
        match ev {
            Event::Eof => break,
            Event::DocType(d) => {
                let body = String::from_utf8_lossy(&d).to_ascii_lowercase();
                if body.contains('[') || body.contains("<!entity") || body.contains("entity") {
                    return Err(FileError::XmlForbidden);
                }
            }
            Event::Start(e) => {
                let name = e.local_name();
                let name = name.as_ref();
                if scalar.is_some() {
                    return Err(FileError::Malformed);
                }
                xml_depth += 1;
                if xml_depth > limits.max_depth + 4 {
                    return Err(FileError::TooComplex);
                }
                match name {
                    b"plist" if seen_plist => return Err(FileError::Malformed),
                    b"plist" => seen_plist = true,
                    b"dict" | b"array" if seen_plist => {
                        w.open(name == b"dict")?;
                        container_depth += 1;
                    }
                    _ if seen_plist => {
                        if let Some(s) = scalar_of(name) {
                            scalar = Some(s);
                            text.clear();
                        } else {
                            return Err(FileError::Malformed);
                        }
                    }
                    _ => return Err(FileError::Unrecognized),
                }
            }
            Event::Empty(e) => {
                let name = e.local_name();
                let name = name.as_ref();
                if !seen_plist {
                    return Err(FileError::Unrecognized);
                }
                match name {
                    b"dict" | b"array" => {
                        w.open(name == b"dict")?;
                        w.close();
                    }
                    _ => match scalar_of(name) {
                        Some(s) => w.scalar(s, String::new())?,
                        None => return Err(FileError::Malformed),
                    },
                }
            }
            Event::End(e) => {
                xml_depth = xml_depth.saturating_sub(1);
                let name = e.local_name();
                let name = name.as_ref();
                match name {
                    b"dict" | b"array" => {
                        w.close();
                        container_depth = container_depth.saturating_sub(1);
                    }
                    b"plist" => {}
                    _ => {
                        if let Some(s) = scalar.take() {
                            w.scalar(s, std::mem::take(&mut text))?;
                        }
                    }
                }
            }
            Event::Text(t) => {
                if scalar.is_some() {
                    let s = t.decode().map_err(|_| FileError::Malformed)?;
                    if text.len() + s.len() > MAX_TEXT_BYTES {
                        return Err(FileError::TooComplex);
                    }
                    text.push_str(&s);
                }
            }
            Event::CData(c) => {
                if scalar.is_some() {
                    let s = String::from_utf8_lossy(&c);
                    if text.len() + s.len() > MAX_TEXT_BYTES {
                        return Err(FileError::TooComplex);
                    }
                    text.push_str(&s);
                }
            }
            Event::GeneralRef(r) => {
                // Never expand a custom entity: only the predefined ones and numbers.
                let resolved: Option<char> = if r.is_char_ref() {
                    r.resolve_char_ref().map_err(|_| FileError::XmlForbidden)?
                } else {
                    match &*r {
                        b"amp" => Some('&'),
                        b"lt" => Some('<'),
                        b"gt" => Some('>'),
                        b"quot" => Some('"'),
                        b"apos" => Some('\''),
                        _ => None,
                    }
                };
                let Some(c) = resolved else {
                    return Err(FileError::XmlForbidden);
                };
                if scalar.is_some() {
                    if text.len() + 4 > MAX_TEXT_BYTES {
                        return Err(FileError::TooComplex);
                    }
                    text.push(c);
                }
            }
            Event::Decl(_) | Event::PI(_) | Event::Comment(_) => {}
        }
    }
    if !seen_plist {
        return Err(FileError::Unrecognized);
    }
    if container_depth != 0 {
        return Err(FileError::Malformed);
    }
    let mut lists = Vec::new();
    let mut truncated_lists = Vec::new();
    let mut merged = 0usize;
    let mut budget = limits.max_output_bytes;
    for l in w.lists {
        // References first: each song id once per list, then at most `max_list_tracks`
        // copies, every copy charged against the output budget BEFORE it is made. A file
        // that points a million times at one long record costs one copy.
        let mut seen: HashSet<i64> = HashSet::with_capacity(l.refs.len().min(4096));
        let mut tracks: Vec<SourceTrack> = Vec::new();
        let mut unique = 0usize;
        for id in &l.refs {
            if !seen.insert(*id) {
                merged += 1;
                continue;
            }
            let Some(t) = w.tracks.get(id) else { continue };
            unique += 1;
            if tracks.len() >= limits.max_list_tracks {
                continue;
            }
            // The record itself and its strings, not only their text.
            let cost = size_of::<SourceTrack>()
                + t.artists.len() * size_of::<String>()
                + t.title.len()
                + t.artists.iter().map(String::len).sum::<usize>()
                + t.album.as_ref().map_or(0, String::len);
            budget = budget.checked_sub(cost).ok_or(FileError::TooComplex)?;
            tracks.push(t.clone());
        }
        if tracks.is_empty() {
            continue;
        }
        if unique > tracks.len() {
            truncated_lists.push((clean(&l.name), unique));
        }
        lists.push(PlaylistForMatching {
            name: clean(&l.name),
            description: None,
            tracks,
        });
    }
    Ok(Library {
        lists,
        merged,
        non_audio: w.non_audio,
        dropped_lists: w.dropped_lists,
        truncated_lists,
        library_truncated: w.truncated_tracks,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
        <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
        <plist version=\"1.0\">\n<dict>\n<key>Major Version</key><integer>1</integer>\n";

    fn track(id: i64, name: &str, artist: &str, extra: &str) -> String {
        format!(
            "<key>{id}</key><dict><key>Track ID</key><integer>{id}</integer>\
             <key>Name</key><string>{name}</string><key>Artist</key><string>{artist}</string>\
             <key>Album</key><string>Alb</string><key>Total Time</key><integer>200000</integer>\
             <key>Location</key><string>file:///C:/secret/x.mp3</string>{extra}</dict>\n"
        )
    }

    fn library(tracks: &str, playlists: &str) -> String {
        format!(
            "{HEAD}<key>Tracks</key><dict>\n{tracks}</dict>\n<key>Playlists</key><array>\n{playlists}</array>\n</dict></plist>"
        )
    }

    fn pl(name: &str, ids: &[i64], extra: &str) -> String {
        let items: String = ids
            .iter()
            .map(|i| format!("<dict><key>Track ID</key><integer>{i}</integer></dict>"))
            .collect();
        format!(
            "<dict><key>Name</key><string>{name}</string>{extra}<key>Playlist Items</key><array>{items}</array></dict>\n"
        )
    }

    fn run(xml: &str) -> Result<Library, FileError> {
        read(
            xml.as_bytes(),
            &FormatLimits::default(),
            &AtomicBool::new(false),
        )
    }

    #[test]
    fn real_header_with_public_doctype_parses_and_nothing_is_fetched() {
        let xml = library(
            &(track(1, "Şarkı &amp; Co", "Sanatçı", "") + &track(2, "Two", "B", "")),
            &(pl("Favoriler", &[2, 1, 99], "")
                + &pl(
                    "Library",
                    &[1],
                    "<key>Master</key><true/><key>Distinguished Kind</key><integer>4</integer>",
                )
                + &pl("Klasör", &[], "<key>Folder</key><true/>")),
        );
        let lib = run(&xml).unwrap();
        assert_eq!(lib.lists.len(), 1);
        let l = &lib.lists[0];
        assert_eq!(l.name, "Favoriler");
        assert_eq!(l.tracks.len(), 2);
        assert_eq!(l.tracks[0].title, "Two");
        assert_eq!(l.tracks[1].title, "Şarkı & Co");
        assert_eq!(l.tracks[1].artists, ["Sanatçı"]);
        assert_eq!(l.tracks[1].duration_ms, Some(200_000));
    }

    #[test]
    fn non_audio_is_skipped() {
        let xml = library(
            &(track(1, "Song", "A", "")
                + &track(2, "Pod", "B", "<key>Podcast</key><true/>")
                + &track(
                    3,
                    "Film",
                    "C",
                    "<key>Kind</key><string>MPEG-4 video file</string>",
                )),
            &pl("L", &[1, 2, 3], ""),
        );
        let lib = run(&xml).unwrap();
        assert_eq!(lib.lists[0].tracks.len(), 1);
        assert_eq!(lib.non_audio, 2);
    }

    #[test]
    fn entity_declarations_and_custom_references_are_rejected() {
        let bomb = "<?xml version=\"1.0\"?><!DOCTYPE plist [<!ENTITY a \"aaaa\"><!ENTITY b \"&a;&a;&a;&a;\">]>\
            <plist><dict><key>Tracks</key><dict/></dict></plist>";
        assert_eq!(run(bomb).err(), Some(FileError::XmlForbidden));
        let xxe = "<?xml version=\"1.0\"?><!DOCTYPE plist [<!ENTITY x SYSTEM \"file:///etc/passwd\">]><plist/>";
        assert_eq!(run(xxe).err(), Some(FileError::XmlForbidden));
        let usage = format!(
            "{HEAD}<key>Tracks</key><dict>{}</dict></dict></plist>",
            track(1, "&custom;", "A", "")
        );
        assert_eq!(run(&usage).err(), Some(FileError::XmlForbidden));
        // The five predefined and numeric references are fine.
        let ok = library(
            &track(1, "a &lt;b&gt; &#x41;&#66; &quot;q&quot; &apos;", "A", ""),
            &pl("L", &[1], ""),
        );
        let lib = run(&ok).unwrap();
        assert_eq!(lib.lists[0].tracks[0].title, "a <b> AB \"q\" '");
    }

    #[test]
    fn deep_nesting_and_limits_are_enforced() {
        let deep = format!(
            "{HEAD}<key>X</key>{}{}</dict></plist>",
            "<array>".repeat(100_000),
            "</array>".repeat(100_000)
        );
        assert_eq!(run(&deep).err(), Some(FileError::TooComplex));
        let tight = FormatLimits {
            max_playlists: 1,
            max_playlist_refs: 3,
            ..FormatLimits::default()
        };
        let xml = library(
            &track(1, "A", "x", ""),
            &(pl("1", &[1], "") + &pl("2", &[1], "")),
        );
        let lib = read(xml.as_bytes(), &tight, &AtomicBool::new(false)).unwrap();
        assert_eq!((lib.lists.len(), lib.dropped_lists), (1, 1));
        let refs = library(&track(1, "A", "x", ""), &pl("1", &[1, 1, 1, 1], ""));
        assert_eq!(
            read(refs.as_bytes(), &tight, &AtomicBool::new(false)).err(),
            Some(FileError::TooComplex)
        );
        let cut = FormatLimits {
            max_list_tracks: 2,
            ..FormatLimits::default()
        };
        let four: String = (1..=4)
            .map(|i| track(i, &format!("T{i}"), "x", ""))
            .collect();
        let many = library(&four, &pl("1", &[1, 2, 3, 4], ""));
        let lib = read(many.as_bytes(), &cut, &AtomicBool::new(false)).unwrap();
        assert_eq!(lib.lists[0].tracks.len(), 2);
        assert_eq!(lib.truncated_lists, [("1".to_owned(), 4)]);
    }

    #[test]
    fn repeated_references_to_one_long_song_cost_one_copy() {
        // ~100k references to one record of maximal text: the copies are charged against
        // the output budget, so duplicates must be dropped BEFORE copying.
        let long = "x".repeat(300);
        let ids = vec![1i64; 100_000];
        let xml = library(&track(1, &long, &long, ""), &pl("L", &ids, ""));
        let tiny = FormatLimits {
            max_output_bytes: 2_000,
            ..FormatLimits::default()
        };
        let lib = read(xml.as_bytes(), &tiny, &AtomicBool::new(false)).unwrap();
        assert_eq!(lib.lists[0].tracks.len(), 1);
        assert_eq!(lib.merged, 99_999);
    }

    #[test]
    fn a_million_references_to_one_long_song_fit_the_limits_and_cost_one_copy() {
        // The hostile file of the review: about a million items (the cap) in one list, all
        // pointing at one record with maximal text. Default limits, default budget.
        let long = "x".repeat(300);
        let items = "<dict><key>Track ID</key><integer>1</integer></dict>".repeat(1_000_000);
        let xml = format!(
            "{HEAD}<key>Tracks</key><dict>{}</dict><key>Playlists</key><array><dict><key>Name</key><string>L</string><key>Playlist Items</key><array>{items}</array></dict></array></dict></plist>",
            track(1, &long, &long, "")
        );
        let lib = run(&xml).unwrap();
        assert_eq!(lib.lists[0].tracks.len(), 1);
        assert_eq!(lib.merged, 999_999);
    }

    #[test]
    fn output_budget_stops_many_lists_pointing_at_the_same_songs() {
        let long = "x".repeat(300);
        let songs: String = (1..=50).map(|i| track(i, &long, &long, "")).collect();
        let ids: Vec<i64> = (1..=50).collect();
        let lists: String = (0..40).map(|i| pl(&format!("L{i}"), &ids, "")).collect();
        let xml = library(&songs, &lists);
        let tiny = FormatLimits {
            max_output_bytes: 100_000,
            ..FormatLimits::default()
        };
        assert_eq!(
            read(xml.as_bytes(), &tiny, &AtomicBool::new(false)).err(),
            Some(FileError::TooComplex)
        );
    }

    #[test]
    fn nested_plist_elements_count_toward_the_depth_limit() {
        let nested = format!(
            "{HEAD}{}{}",
            "<plist>".repeat(100_000),
            "</plist>".repeat(100_000)
        );
        let err = run(&nested).err();
        assert!(
            matches!(err, Some(FileError::Malformed | FileError::TooComplex)),
            "{err:?}"
        );
        let deep = format!(
            "{HEAD}<key>X</key>{}1{}</dict></plist>",
            "<array>".repeat(60),
            "</array>".repeat(60)
        );
        assert_eq!(run(&deep).err(), Some(FileError::TooComplex));
    }

    #[test]
    fn a_huge_text_event_is_cut_while_reading_not_after() {
        // An endless text node: the old reader kept collecting it (until memory ran out).
        // The guard stops the stream shortly after the run limit.
        struct Endless {
            head: std::io::Cursor<Vec<u8>>,
            served: usize,
        }
        impl Read for Endless {
            fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
                let n = self.head.read(out)?;
                if n > 0 {
                    return Ok(n);
                }
                self.served += out.len();
                assert!(self.served < 4 * 1024 * 1024, "read {} bytes", self.served);
                out.fill(b'a');
                Ok(out.len())
            }
        }
        let head = format!("{HEAD}<key>Tracks</key><string>").into_bytes();
        let src = std::io::BufReader::with_capacity(
            64 * 1024,
            Endless {
                head: std::io::Cursor::new(head),
                served: 0,
            },
        );
        let err = read(src, &FormatLimits::default(), &AtomicBool::new(false)).err();
        assert_eq!(err, Some(FileError::TooComplex));
    }

    #[test]
    fn truncated_and_garbage_input_do_not_panic() {
        let xml = library(&track(1, "A", "x", ""), &pl("L", &[1], ""));
        for n in (0..xml.len()).step_by(7) {
            if xml.is_char_boundary(n) {
                let _ = run(&xml[..n]);
            }
        }
        for s in [
            "",
            "<",
            "<plist",
            "<plist><dict><key>",
            "not xml at all",
            "<a><b></a>",
            "\u{0}\u{1}",
        ] {
            let _ = run(s);
        }
        assert_eq!(
            run("<html><body/></html>").err(),
            Some(FileError::Unrecognized)
        );
    }

    #[test]
    fn cancel_is_honoured() {
        let mut tracks = String::new();
        for i in 0..2000 {
            tracks.push_str(&track(i, "A", "x", ""));
        }
        let xml = library(&tracks, "");
        assert_eq!(
            read(
                xml.as_bytes(),
                &FormatLimits::default(),
                &AtomicBool::new(true)
            )
            .err(),
            Some(FileError::Cancelled)
        );
    }

    /// A document offered as ONE slice (like `&[u8]`), counting what the parser took.
    struct Whole<'a> {
        data: &'a [u8],
        taken: std::rc::Rc<std::cell::Cell<usize>>,
    }
    impl Read for Whole<'_> {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            let n = self.data.read(out)?;
            self.taken.set(self.taken.get() + n);
            Ok(n)
        }
    }
    impl BufRead for Whole<'_> {
        fn fill_buf(&mut self) -> io::Result<&[u8]> {
            Ok(self.data)
        }
        fn consume(&mut self, n: usize) {
            self.data = &self.data[n..];
            self.taken.set(self.taken.get() + n);
        }
    }

    #[test]
    fn every_event_kind_is_cut_at_the_budget_even_when_full_of_angle_brackets() {
        const BIG: usize = 4 * 1024 * 1024;
        let start = "<?xml version=\"1.0\"?><plist><dict><key>Tracks</key>";
        for (what, open, fill) in [
            ("cdata", format!("{start}<string><![CDATA["), "<"),
            ("cdata >", format!("{start}<string><![CDATA["), ">"),
            ("comment", format!("{start}<!--"), "<>"),
            ("pi", format!("{start}<?x "), "<"),
            (
                "doctype",
                "<?xml version=\"1.0\"?><!DOCTYPE plist \"".to_owned(),
                "<",
            ),
            ("tag", format!("{start}<string a=\""), "<"),
            ("text", format!("{start}<string>"), "a"),
        ] {
            let xml = format!("{open}{}", fill.repeat(BIG / fill.len()));
            // UTF-8 as one slice, and the same document as UTF-16.
            let wide: Vec<u8> = xml.encode_utf16().flat_map(u16::to_le_bytes).collect();
            for utf16 in [false, true] {
                let taken = std::rc::Rc::new(std::cell::Cell::new(0));
                let src = Whole {
                    data: if utf16 { &wide } else { xml.as_bytes() },
                    taken: taken.clone(),
                };
                let lim = FormatLimits::default();
                let no = AtomicBool::new(false);
                let r = if utf16 {
                    read(
                        super::super::decode::Utf16Reader::new(src, false),
                        &lim,
                        &no,
                    )
                } else {
                    read(src, &lim, &no)
                };
                assert_eq!(r.err(), Some(FileError::TooComplex), "{what} utf16={utf16}");
                assert!(
                    taken.get() < 256 * 1024,
                    "{what} utf16={utf16}: {} bytes read for one event",
                    taken.get()
                );
            }
        }
    }

    #[test]
    fn the_budget_is_per_event_not_per_document() {
        // Many events of ordinary size, together far more than one event may have.
        let tracks: String = (0..3000)
            .map(|i| track(i, &format!("Song {i} <!-- a > b < c -->"), "A", ""))
            .collect();
        let xml = library(&tracks, &pl("L", &[1, 2], ""));
        assert!(xml.len() > 4 * MAX_EVENT_BYTES);
        assert_eq!(run(&xml).unwrap().lists[0].tracks.len(), 2);
    }

    #[test]
    fn the_output_budget_counts_the_record_itself() {
        // Many short songs referenced from many lists: the text is tiny, the records are not.
        let tracks: String = (0..100).map(|i| track(i, "S", "A", "")).collect();
        let ids: Vec<i64> = (0..100).collect();
        let lists: String = (0..50).map(|i| pl(&format!("L{i}"), &ids, "")).collect();
        let xml = library(&tracks, &lists);
        let budget = |max_output_bytes| {
            let lim = FormatLimits {
                max_output_bytes,
                ..FormatLimits::default()
            };
            read(xml.as_bytes(), &lim, &AtomicBool::new(false)).map(|l| l.lists.len())
        };
        let real = 50 * 100 * (size_of::<SourceTrack>() + size_of::<String>());
        assert_eq!(budget(real), Err(FileError::TooComplex));
        assert_eq!(budget(real * 2), Ok(50));
    }
}
