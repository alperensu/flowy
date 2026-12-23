//! Search ranking: which result the user means. Pure functions over already read data (no
//! database, no clock, no network), shared by the search page, quick search, the phone and MCP.
//!
//! The order is decided in steps, the first difference wins:
//!
//! 1. **Text class** ([`TextClass`]): how well a result matches what was typed. Intent comes
//!    first: "lodos mira" names a singer, so a song of the same name by somebody else is in a
//!    lower class and no amount of listening lifts it over the right one.
//! 2. **Personal tier** ([`Tier`]): inside one class the results are equally good readings of
//!    the query, so what the user does with music decides: the result they picked for this
//!    query before, songs that are theirs, songs by artists they listen to, everything else.
//! 3. **Version**: a live, remix or cover nobody asked for goes below the plain song.
//! 4. **Score** inside the tier (the `W_*` weights), then the provider's order.

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashSet};

use flowy_plugin_api::Track;

use crate::search_fold::{fold_search, loses_spaces};

// ---- weights --------------------------------------------------------------------------------

/// An explicit like is the clearest "this one is mine".
const W_LIKED: f32 = 2.0;
/// Put in a playlist by hand: nearly as clear, but lists are also imported in bulk.
const W_LISTED: f32 = 1.5;
/// Downloads follow lists and likes, so alone they say less.
const W_DOWNLOADED: f32 = 1.0;
/// Times `ln(1 + decayed plays)`: ten recent plays weigh about as much as a like, and the
/// hundredth play adds little.
const W_PLAYS: f32 = 1.0;
/// Artist weight, scaled to `0..=1`: separates two songs of the user by the favourite artist.
const W_ARTIST: f32 = 1.0;
/// A title that is the query apart from an unfinished or misspelled word is a closer reading
/// than a title that only contains it.
const W_WHOLE_TITLE: f32 = 1.0;
/// A title that starts with the query is slightly closer than one with it in the middle.
const W_TITLE_START: f32 = 0.5;
/// Cost of one place in the provider's order; keeps popularity as a tie-break between artists
/// the user likes about equally.
const RANK_STEP: f32 = 0.02;

/// Decayed plays from which a song counts as the user's own: one play in the last month. An old
/// single play (often a wrong pick from a search) does not outrank a loved artist.
const OWN_MIN_PLAYS: f32 = 0.5;
/// Plays (decayed) that make a song one the user returns to, as clear as a like.
const FAVORITE_MIN_PLAYS: f32 = 3.0;
/// Artist weight (decayed plays) from which the user "listens to" an artist.
const ARTIST_MIN_WEIGHT: f32 = 0.2;
/// Artist weight that counts as a full-strength favourite.
const ARTIST_FULL_WEIGHT: f32 = 20.0;
/// Below this a remembered choice has faded and is ignored.
pub(crate) const CHOICE_MIN: f32 = 0.1;
/// A result picked for the same query about twice is what the query means to this user: it is
/// treated as an exact match. A single pick (maybe a slip) only leads its own text class.
const CHOICE_SURE: f32 = 1.6;

/// Two recordings with the same title, version and artist are one song when their lengths are
/// this close. An unmarked live take differs more.
const SAME_SONG_TOLERANCE_MS: u64 = 10_000;
/// A clip has an intro or an outro around the same recording.
const SAME_SONG_VIDEO_TOLERANCE_MS: u64 = 60_000;

/// Bounds the matching work for absurdly long titles and queries.
const MAX_TOKENS: usize = 24;
/// Results looked at when deciding whether the query names an artist.
const TOP_WINDOW: usize = 10;

// ---- text analysis --------------------------------------------------------------------------

const V_LIVE: u16 = 1;
const V_REMIX: u16 = 1 << 1;
const V_COVER: u16 = 1 << 2;
const V_ACOUSTIC: u16 = 1 << 3;
const V_KARAOKE: u16 = 1 << 4;
const V_SPED: u16 = 1 << 5;
const V_SLOWED: u16 = 1 << 6;
const V_INSTRUMENTAL: u16 = 1 << 7;
const V_OTHER: u16 = 1 << 8;

/// Words (folded) that mark another version of a song. `true`: marks it anywhere in the title;
/// `false`: only in brackets, after a dash or as the last word, because it is also an ordinary
/// title word ("Live Forever", "Canlı Bomba").
const VERSION_WORDS: &[(&str, u16, bool)] = &[
    ("live", V_LIVE, false),
    ("canli", V_LIVE, false),
    ("konser", V_LIVE, false),
    ("konseri", V_LIVE, false),
    ("remix", V_REMIX, true),
    ("rmx", V_REMIX, true),
    ("mix", V_REMIX, false),
    ("cover", V_COVER, false),
    ("acoustic", V_ACOUSTIC, false),
    ("akustik", V_ACOUSTIC, false),
    ("unplugged", V_ACOUSTIC, false),
    ("karaoke", V_KARAOKE, true),
    ("nightcore", V_SPED, true),
    ("spedup", V_SPED, true),
    ("hizlandirilmis", V_SPED, true),
    ("slowed", V_SLOWED, true),
    ("yavaslatilmis", V_SLOWED, true),
    ("reverb", V_SLOWED, false),
    ("instrumental", V_INSTRUMENTAL, true),
    ("enstrumantal", V_INSTRUMENTAL, true),
    ("8d", V_OTHER, true),
    ("mashup", V_OTHER, true),
    ("demo", V_OTHER, false),
    ("hour", V_OTHER, false),
    ("hours", V_OTHER, false),
];

/// Words of a bracket or dash part that say nothing about which song it is.
const NOISE_WORDS: &[&str] = &[
    "official",
    "resmi",
    "music",
    "muzik",
    "video",
    "videosu",
    "klip",
    "klibi",
    "clip",
    "audio",
    "ses",
    "lyric",
    "lyrics",
    "sozleri",
    "sozlu",
    "visualizer",
    "visualiser",
    "hd",
    "hq",
    "4k",
    "mv",
    "remaster",
    "remastered",
    "explicit",
    "original",
    "orijinal",
    "version",
    "versiyon",
    "full",
    "single",
    "album",
    "deluxe",
    "edition",
];

/// Query words people add around a title; they count when a result has them and are ignored
/// when it does not.
const FILLER_WORDS: &[&str] = &[
    "sarkisi", "sarki", "dinle", "song", "mp3", "sozleri", "lyrics", "official", "video", "klip",
    "feat", "ft",
];
/// "Karma albümü" asks for the album, not for the song of the same name.
const ALBUM_WORDS: &[&str] = &["album", "albumu"];
const FEAT_WORDS: &[&str] = &["feat", "ft", "featuring"];

/// `zone`: the word stands in a bracket, after a dash, at the end of a title or in the query.
fn version_flag(word: &str, zone: bool) -> u16 {
    VERSION_WORDS
        .iter()
        .find(|(w, _, anywhere)| *w == word && (zone || *anywhere))
        .map_or(0, |(_, f, _)| *f)
}

/// Version marks of the words of one part of a title (or of the query, `zone`); phrases of two
/// words ("sped up", "slowed reverb") mark both.
fn version_marks(words: &[&str], zone: bool) -> Vec<u16> {
    let last = words.len().saturating_sub(1);
    let mut marks: Vec<u16> = words
        .iter()
        .enumerate()
        .map(|(i, w)| version_flag(w, zone || (i > 0 && i == last)))
        .collect();
    for i in 1..words.len() {
        match (words[i - 1], words[i]) {
            ("sped" | "speed", "up") => {
                marks[i - 1] = V_SPED;
                marks[i] = V_SPED;
            }
            ("slowed", "reverb") => marks[i] = V_SLOWED,
            // "Slowed and Reverb"
            ("and" | "ve", "reverb") if i > 1 && words[i - 2] == "slowed" => {
                marks[i - 1] = V_SLOWED;
                marks[i] = V_SLOWED;
            }
            // "Acoustic Version" at the end, without brackets.
            (kind, "version" | "versiyon") if i > 1 && i == last => {
                let mark = version_flag(kind, true);
                if mark != 0 {
                    marks[i - 1] = mark;
                    marks[i] = mark;
                }
            }
            _ => {}
        }
    }
    marks
}

/// Words that only join the parts of a version note ("Live in Izmir").
const JOINING_WORDS: &[&str] = &["in", "at", "from", "and", "ve", "the", "by"];
/// What follows "official" when it is a note about the upload.
const CLIP_NOTES: &[&str] = &[
    "video",
    "videosu",
    "klip",
    "klibi",
    "clip",
    "mv",
    "audio",
    "lyric",
    "lyrics",
    "visualizer",
    "visualiser",
];
/// Title words that say the recording is a clip.
const VIDEO_WORDS: &[&str] = &["video", "videosu", "klip", "klibi", "clip", "mv"];

fn is_year(w: &str) -> bool {
    w.len() == 4 && w.bytes().all(|b| b.is_ascii_digit())
}

/// Folded text of one recording, ready for matching. Built once per library song.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SongText {
    /// Title without featured artists, "official video" notes, version words and an "Artist - "
    /// part; folded words separated by single spaces.
    title: Box<str>,
    /// Folded artist names, one per line.
    artists: Box<str>,
    /// Folded words of artists credited inside the title.
    feat: Box<str>,
    album: Box<str>,
    versions: u16,
    /// What tells two versions of one kind apart ("dj ali" of "Dj Ali Remix", "izmir" of
    /// "Live in Izmir"), folded words.
    detail: Box<str>,
    video: bool,
    /// The title was written with its letters apart and its words cannot be told apart any more
    /// ("S E V M E M İ Ş G İ B İ").
    run_together: bool,
    duration_ms: Option<u64>,
}

impl SongText {
    pub fn new<'a>(
        title: &str,
        artists: impl IntoIterator<Item = &'a str>,
        album: Option<&str>,
        duration_ms: Option<u64>,
    ) -> SongText {
        let mut names = String::new();
        for a in artists.into_iter().take(10) {
            let n = fold_search(a.trim().trim_end_matches(" - Topic"));
            if n.is_empty() {
                continue;
            }
            if !names.is_empty() {
                names.push('\n');
            }
            names.push_str(&n);
        }
        let mut t = SongText {
            artists: names.into(),
            duration_ms: duration_ms.filter(|d| *d > 0),
            ..Default::default()
        };
        t.read_title(title);
        t.run_together = loses_spaces(title);
        if let Some(album) = album {
            // A song of a concert album is a live take even when its title does not say so.
            let (main, zones) = split_zones(album);
            for w in zones.iter().flat_map(|z| z.split(' ')) {
                t.versions |= version_flag(w, true) & V_LIVE;
            }
            // "Live at Izmir", "Konser Kayıtları"; not "Live Your Life".
            let words: Vec<&str> = main.split(' ').collect();
            if words.iter().any(|w| matches!(*w, "konser" | "konseri"))
                || (words[0] == "live"
                    && words
                        .get(1)
                        .is_some_and(|w| matches!(*w, "at" | "in" | "from")))
            {
                t.versions |= V_LIVE;
            }
            t.album = main.into();
        }
        t
    }

    pub fn of(track: &Track) -> SongText {
        SongText::new(
            &track.title,
            track.artists.iter().map(|a| a.name.as_str()),
            track.album.as_ref().map(|a| a.name.as_str()),
            track.duration_ms,
        )
    }

    fn read_title(&mut self, title: &str) {
        let (main, zones) = split_zones(title);
        let split = !zones.is_empty();
        let mut feat = String::new();
        let mut detail = String::new();
        let mut kept: Vec<&str> = Vec::new();
        let mut first = "";
        for (i, part) in std::iter::once(&main).chain(&zones).enumerate() {
            let zone = i > 0;
            let mut words: Vec<&str> = part.split(' ').filter(|w| !w.is_empty()).collect();
            if words.is_empty() {
                continue;
            }
            if zone && FEAT_WORDS.contains(&words[0]) {
                push_words(&mut feat, &words[1..]);
                continue;
            }
            // "Title feat. Somebody" without brackets.
            if let Some(p) = words.iter().skip(1).position(|w| FEAT_WORDS.contains(w)) {
                push_words(&mut feat, &words[p + 2..]);
                words.truncate(p + 1);
            }
            // "Title Official Video" without brackets; "My Official Story" and "My Official
            // Music" stay whole.
            let clip = |i: usize| words.get(i).is_some_and(|w| CLIP_NOTES.contains(w));
            if let Some(p) = (1..words.len()).find(|&p| {
                matches!(words[p], "official" | "resmi")
                    && (clip(p + 1)
                        || (words
                            .get(p + 1)
                            .is_some_and(|w| matches!(*w, "music" | "muzik"))
                            && clip(p + 2))
                        || words.get(p + 1).is_some_and(|w| version_flag(w, true) != 0))
            }) {
                let end = (p..words.len())
                    .find(|&e| !NOISE_WORDS.contains(&words[e]))
                    .unwrap_or(words.len());
                self.video |= words[p..end].iter().any(|w| VIDEO_WORDS.contains(w));
                words.drain(p..end);
            }
            let marks = version_marks(&words, zone);
            let flags = marks.iter().fold(0, |f, m| f | m);
            if zone && flags != 0 {
                self.versions |= flags;
                let rest: Vec<&str> = words
                    .iter()
                    .zip(&marks)
                    .filter(|(w, m)| {
                        **m == 0 && !NOISE_WORDS.contains(w) && !JOINING_WORDS.contains(w)
                    })
                    .map(|(w, _)| *w)
                    .collect();
                push_words(&mut detail, &rest);
                continue;
            }
            if zone && words.iter().all(|w| NOISE_WORDS.contains(w) || is_year(w)) {
                self.video |= words.iter().any(|w| VIDEO_WORDS.contains(w));
                continue;
            }
            if first.is_empty() {
                first = part;
            }
            // "Artist - Title": the side that is the artist is not part of the title.
            if split && self.artist_names().any(|a| a == part) {
                continue;
            }
            let before = kept.len();
            kept.extend(
                words
                    .iter()
                    .zip(&marks)
                    .filter(|(_, m)| **m == 0)
                    .map(|(w, _)| *w),
            );
            if kept.len() == before {
                // The title is nothing but such a word ("Remix"): it is the title.
                kept.extend(&words);
            } else {
                self.versions |= flags;
            }
        }
        self.title = if kept.is_empty() {
            first.into()
        } else {
            kept.join(" ").into()
        };
        self.feat = feat.into();
        self.detail = detail.into();
    }

    fn title_words(&self) -> impl Iterator<Item = &str> {
        self.title.split(' ').filter(|w| !w.is_empty())
    }

    /// The title written as one word ("birtanem" finds "Bir Tanem").
    pub(crate) fn title_joined(&self) -> String {
        self.title_words().collect()
    }

    pub(crate) fn is_run_together(&self) -> bool {
        self.run_together
    }

    fn artist_names(&self) -> impl Iterator<Item = &str> {
        self.artists.split('\n').filter(|a| !a.is_empty())
    }

    fn artist_words(&self) -> impl Iterator<Item = &str> {
        self.artists
            .split(['\n', ' '])
            .chain(self.feat.split(' '))
            .filter(|w| !w.is_empty())
    }

    fn album_words(&self) -> impl Iterator<Item = &str> {
        self.album.split(' ').filter(|w| !w.is_empty())
    }

    fn detail_words(&self) -> impl Iterator<Item = &str> {
        self.detail.split(' ').filter(|w| !w.is_empty())
    }

    /// Every word a query can find this song by.
    pub(crate) fn words(&self) -> impl Iterator<Item = &str> {
        self.title_words()
            .chain(self.artist_words())
            .chain(self.album_words())
            .chain(self.detail_words())
    }

    /// Everybody credited, in the artist list or inside the title.
    fn credits(&self) -> BTreeSet<&str> {
        self.artist_words().collect()
    }

    /// The same recording, possibly under another id: equal title and version, the same people
    /// and close lengths. Another remix, concert or cover, or a take with a guest, is another
    /// song.
    pub fn same_song(&self, other: &SongText) -> bool {
        if self.versions != other.versions
            || self.title.is_empty()
            || self.title != other.title
            || self.detail_words().collect::<BTreeSet<_>>()
                != other.detail_words().collect::<BTreeSet<_>>()
            || !self
                .artist_names()
                .any(|a| other.artist_names().any(|b| a == b))
        {
            return false;
        }
        let (a, b) = (self.credits(), other.credits());
        // A solo take and a duet are two songs. Only a clip names nobody but its channel: one
        // name that is among the artists of the song.
        let bare_clip = |s: &SongText| s.video && s.artist_names().count() == 1;
        if a != b && !(bare_clip(self) && a.is_subset(&b) || bare_clip(other) && b.is_subset(&a)) {
            return false;
        }
        let guests = |s: &SongText, of: &BTreeSet<&str>| {
            s.feat.split(' ').all(|w| w.is_empty() || of.contains(w))
        };
        if !guests(self, &b) || !guests(other, &a) {
            return false;
        }
        let gap = match (self.duration_ms, other.duration_ms) {
            (Some(a), Some(b)) => Some(a.abs_diff(b)),
            _ => None,
        };
        let most = if self.video || other.video {
            SAME_SONG_VIDEO_TOLERANCE_MS
        } else {
            SAME_SONG_TOLERANCE_MS
        };
        gap.is_none_or(|g| g <= most)
    }

    /// A plain upload of the song rather than a clip (the better copy of two provider rows).
    pub fn is_clip(&self) -> bool {
        self.video
    }

    /// Text that identifies the song independent of its id (what a remembered choice stores).
    pub fn identity(&self) -> String {
        format!(
            "{}|{}|{}|{}|{}",
            self.title,
            self.versions,
            self.detail,
            self.artist_names().next().unwrap_or(""),
            self.feat
        )
    }

    /// Folded name of the first artist.
    pub fn first_artist(&self) -> &str {
        self.artist_names().next().unwrap_or("")
    }

    /// Folded title.
    pub fn title(&self) -> &str {
        &self.title
    }
}

fn push_words(out: &mut String, words: &[&str]) {
    for w in words {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(w);
    }
}

/// Splits a title into the text before the first dash (without brackets) and the other parts
/// (brackets, text after a dash), all folded.
fn split_zones(s: &str) -> (String, Vec<String>) {
    let mut parts = vec![String::new()];
    let mut depth = 0usize;
    // Part that text outside brackets belongs to.
    let mut outer = 0usize;
    let mut after_space = false;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '(' | '[' | '{' => {
                depth += 1;
                parts.push(String::new());
            }
            ')' | ']' | '}' if depth > 0 => {
                depth -= 1;
                parts[outer].push(' ');
            }
            '-' | '\u{2013}' | '\u{2014}' | '|'
                if depth == 0 && after_space && chars.peek() == Some(&' ') =>
            {
                parts.push(String::new());
                outer = parts.len() - 1;
            }
            c => {
                let at = if depth > 0 { parts.len() - 1 } else { outer };
                parts[at].push(c);
            }
        }
        after_space = c == ' ';
    }
    let mut it = parts.into_iter().map(|p| fold_search(&p));
    let main = it.next().unwrap_or_default();
    (main, it.filter(|p| !p.is_empty()).collect())
}

// ---- query ----------------------------------------------------------------------------------

/// The typed text, folded and split.
#[derive(Debug, Clone, Default)]
pub struct Query {
    text: String,
    words: Vec<String>,
    /// The word may be missing from a result (filler, or a suffix after an apostrophe).
    optional: Vec<bool>,
    /// Version marks of the words ("remix", "sped" + "up").
    marks: Vec<u16>,
    /// The words that must be there, written as one.
    joined: String,
    wants_album: bool,
}

impl Query {
    pub fn new(q: &str) -> Query {
        let mut words: Vec<String> = Vec::new();
        let mut optional: Vec<bool> = Vec::new();
        // "Mira'nın lodosu": what follows an apostrophe is a suffix, not a word to look for.
        for (i, part) in q.split(['\'', '\u{2019}']).enumerate() {
            let suffix = i > 0 && part.chars().next().is_some_and(char::is_alphanumeric);
            for (j, w) in fold_search(part).split(' ').enumerate() {
                if w.is_empty() {
                    continue;
                }
                let filler = FILLER_WORDS.contains(&w) || ALBUM_WORDS.contains(&w);
                optional.push(filler || (suffix && j == 0 && w.chars().count() <= 4));
                words.push(w.to_string());
            }
        }
        words.truncate(MAX_TOKENS);
        optional.truncate(MAX_TOKENS);
        if optional.iter().all(|o| *o) {
            // "Şarkı" alone is a title.
            optional.fill(false);
        }
        let wants_album = words
            .iter()
            .zip(&optional)
            .any(|(w, o)| *o && ALBUM_WORDS.contains(&w.as_str()));
        let marks = version_marks(&words.iter().map(String::as_str).collect::<Vec<_>>(), true);
        Query {
            text: fold_search(q),
            joined: words
                .iter()
                .zip(&optional)
                .filter(|(_, o)| !**o)
                .map(|(w, _)| w.as_str())
                .collect(),
            words,
            optional,
            marks,
            wants_album,
        }
    }

    /// Folded query; the key of remembered choices.
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }

    fn required(&self) -> impl Iterator<Item = &str> {
        self.words
            .iter()
            .zip(&self.optional)
            .filter(|(_, o)| !**o)
            .map(|(w, _)| w.as_str())
    }

    /// Words every matching song contains somewhere. A version word may be answered by the
    /// version mark instead, so it is left out unless it is all there is.
    pub(crate) fn index_words(&self) -> Vec<&str> {
        let plain: Vec<&str> = self
            .words
            .iter()
            .zip(self.optional.iter().zip(&self.marks))
            .filter(|(_, (optional, mark))| !**optional && **mark == 0)
            .map(|(w, _)| w.as_str())
            .collect();
        if plain.is_empty() {
            self.required().collect()
        } else {
            plain
        }
    }

    pub(crate) fn joined(&self) -> &str {
        &self.joined
    }

    /// Whether the query (without optional words) is exactly this folded name.
    fn is_name(&self, name: &str) -> bool {
        self.required().eq(name.split(' '))
    }
}

/// How a typed word matches a word of a result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum WordMatch {
    Typo,
    Prefix,
    Exact,
}

/// Fewest letters of an unfinished word that is still looked up.
const MIN_PREFIX: usize = 2;

/// Counted in characters: one Cyrillic or Japanese letter is not yet the beginning of a word.
pub(crate) fn is_prefix_long(typed: &str) -> bool {
    typed.chars().nth(MIN_PREFIX - 1).is_some()
}

fn match_word(typed: &str, word: &str) -> Option<WordMatch> {
    if typed == word {
        Some(WordMatch::Exact)
    } else if word.starts_with(typed) && is_prefix_long(typed) {
        Some(WordMatch::Prefix)
    } else {
        is_typo(typed, word).then_some(WordMatch::Typo)
    }
}

/// One slip (missing, extra, wrong or swapped letter) in a word of four letters or more, two
/// from eight. Short words need the same first letter: there one letter makes another word.
pub(crate) fn is_typo(typed: &str, word: &str) -> bool {
    // Cheap rejects before any allocation: this runs over every word of the library.
    // Two letters are at most eight bytes.
    if typed.len() < 4 || word.len() < 3 || typed.len().abs_diff(word.len()) > 8 {
        return false;
    }
    if typed.is_ascii() && word.is_ascii() {
        // A slip changes at most two letters of the set of letters.
        let letters = |s: &str| s.bytes().fold(0u32, |m, b| m | 1 << (b & 31));
        let max = if typed.len() < 8 { 1 } else { 2 };
        if typed.len().abs_diff(word.len()) > max
            || (letters(typed) ^ letters(word)).count_ones() as usize > 2 * max
        {
            return false;
        }
    }
    let a: Vec<char> = typed.chars().collect();
    let b: Vec<char> = word.chars().collect();
    let max = match a.len() {
        0..4 => return false,
        4..8 => 1,
        _ => 2,
    };
    if a.len() > 40
        || a.len().abs_diff(b.len()) > max
        || (a.len() < 6 && a[0] != b[0])
        || a.iter().any(char::is_ascii_digit)
    {
        return false;
    }
    // Optimal string alignment distance over three rolling rows.
    let mut before = vec![0usize; b.len() + 1];
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0usize; b.len() + 1];
    for i in 1..=a.len() {
        cur[0] = i;
        let mut best = i;
        for j in 1..=b.len() {
            let mut v = (prev[j] + 1)
                .min(cur[j - 1] + 1)
                .min(prev[j - 1] + usize::from(a[i - 1] != b[j - 1]));
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                v = v.min(before[j - 2] + 1);
            }
            cur[j] = v;
            best = best.min(v);
        }
        if best > max {
            return false;
        }
        std::mem::swap(&mut before, &mut prev);
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()] <= max
}

// ---- text class -----------------------------------------------------------------------------

/// How well a result answers the typed text. Results of one class are equally good readings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TextClass {
    /// The whole title was typed (perhaps with the artist), or exactly the artist's name.
    Full,
    /// Every typed word is there, as a word or its beginning, but the title says more.
    Close,
    /// Every typed word is there once a misspelling is forgiven.
    Near,
    /// Every typed word is there only with the help of the album name.
    Album,
    /// Some typed words are missing: only the provider knows why it answered this.
    Weak,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct TextMatch {
    class: TextClass,
    closeness: f32,
    /// The query spells out an artist of this song next to its title.
    names_artist: bool,
    /// Every typed word is, as typed, a word of the title.
    in_title: bool,
    /// The song has a version mark the query does not mention.
    unwanted_version: bool,
    /// A typed word ("live") is answered by the version mark, not by the title or the artist.
    by_version: bool,
}

/// "gbi" for "gibi": words this short are otherwise never corrected, so only a letter left out
/// after the first one counts, and only next to a word that is right (see [`match_song`]).
pub(crate) fn is_short_slip(typed: &str, word: &str) -> bool {
    if typed.len() < 3 || word.len() <= typed.len() || word.len() > 16 {
        return false;
    }
    let (mut a, mut b) = (typed.chars(), word.chars());
    if typed.chars().count() != 3 || word.chars().count() != 4 || a.next() != b.next() {
        return false;
    }
    a.all(|c| b.any(|w| w == c))
}

/// The typed words that together spell `title`, a title whose spaces are lost: "sevmemiş gibi"
/// for "sevmemisgibi". The best match, of the most words.
fn spelled_by(words: &[String], title: &str) -> Option<(WordMatch, std::ops::Range<usize>)> {
    let mut best: Option<(WordMatch, std::ops::Range<usize>)> = None;
    for from in 0..words.len() {
        let mut whole = words[from].clone();
        for to in from + 2..=words.len() {
            whole.push_str(&words[to - 1]);
            let Some(m) = match_word(&whole, title) else {
                continue;
            };
            if best
                .as_ref()
                .is_none_or(|(b, r)| (m, to - from) > (*b, r.len()))
            {
                best = Some((m, from..to));
            }
        }
    }
    best
}

fn match_song(q: &Query, s: &SongText) -> TextMatch {
    let title: Vec<&str> = s.title_words().take(MAX_TOKENS).collect();
    let artists: Vec<&str> = s.artist_words().take(MAX_TOKENS).collect();
    let mut used: Vec<Option<WordMatch>> = vec![None; title.len()];
    let mut found: Vec<Option<WordMatch>> = vec![None; q.words.len()];
    // Exact title words first, each used once ("Kuzu" is not all of "Kuzu Kuzu").
    for (w, f) in q.words.iter().zip(&mut found) {
        if let Some(j) = (0..title.len()).find(|&j| used[j].is_none() && title[j] == w) {
            used[j] = Some(WordMatch::Exact);
            *f = Some(WordMatch::Exact);
        }
    }
    let in_title = found
        .iter()
        .zip(&q.optional)
        .all(|(f, optional)| f.is_some() || *optional);
    // "birtanem ozan": the title written as one word, next to the artist.
    if title.len() > 1 && used.iter().all(Option::is_none) {
        let whole = title.concat();
        if let Some(i) = q.words.iter().position(|w| *w == whole) {
            used.fill(Some(WordMatch::Exact));
            found[i] = Some(WordMatch::Exact);
        }
    }
    if s.run_together {
        for (j, t) in title.iter().enumerate() {
            if used[j].is_none()
                && let Some((m, range)) = spelled_by(&q.words, t)
                && found[range.clone()].iter().all(Option::is_none)
            {
                used[j] = Some(m);
                found[range].fill(Some(m));
            }
        }
    }
    // A slip in a short word counts only next to a longer word of the title that is right.
    let sure = q
        .words
        .iter()
        .zip(&found)
        .any(|(w, f)| *f == Some(WordMatch::Exact) && w.chars().count() > 3);
    let mut wanted = 0u16;
    let mut names_artist = false;
    let mut by_version = false;
    for ((w, flag), f) in q.words.iter().zip(&q.marks).zip(&mut found) {
        let flag = *flag;
        wanted |= flag;
        if f.is_some() {
            continue;
        }
        if artists.iter().any(|a| a == w) {
            *f = Some(WordMatch::Exact);
            names_artist = true;
            continue;
        }
        if flag & s.versions != 0 {
            by_version = true;
            *f = Some(WordMatch::Exact);
            continue;
        }
        if s.detail_words().any(|d| d == w) {
            // "dj ali" of "Lodos (Dj Ali Remix)".
            *f = Some(WordMatch::Exact);
            continue;
        }
        let in_title = title
            .iter()
            .enumerate()
            .filter_map(|(j, t)| {
                match_word(w, t)
                    .or_else(|| (sure && is_short_slip(w, t)).then_some(WordMatch::Typo))
                    .map(|m| (m, used[j].is_none(), j))
            })
            .max();
        let in_artist = artists.iter().filter_map(|a| match_word(w, a)).max();
        match (in_title, in_artist) {
            (Some((m, _, j)), a) if a.is_none_or(|a| m >= a) => {
                used[j] = used[j].max(Some(m));
                *f = Some(m);
            }
            (_, Some(a)) => {
                *f = Some(a);
                names_artist = true;
            }
            _ => {}
        }
    }
    let missing = |found: &[Option<WordMatch>]| {
        found
            .iter()
            .zip(&q.optional)
            .any(|(f, optional)| f.is_none() && !optional)
    };
    // "birtanem" and "Bir Tanem" are the same title.
    let same_joined = !title.is_empty() && title.concat() == q.joined;
    let title_whole = same_joined || (!title.is_empty() && used.iter().all(Option::is_some));
    let title_exact =
        same_joined || (title_whole && used.iter().all(|u| *u == Some(WordMatch::Exact)));
    let all_exact = same_joined
        || found
            .iter()
            .zip(&q.optional)
            .all(|(f, optional)| *f == Some(WordMatch::Exact) || (*optional && f.is_none()));
    let class = if (title_exact && all_exact) || s.artist_names().any(|a| q.is_name(a)) {
        TextClass::Full
    } else if !missing(&found) {
        if found.contains(&Some(WordMatch::Typo)) {
            TextClass::Near
        } else {
            TextClass::Close
        }
    } else {
        for (w, f) in q.words.iter().zip(&mut found) {
            if f.is_none() {
                *f = s
                    .album_words()
                    .filter_map(|a| match_word(w, a))
                    .max()
                    .filter(|m| *m > WordMatch::Typo);
            }
        }
        if missing(&found) {
            TextClass::Weak
        } else {
            TextClass::Album
        }
    };
    TextMatch {
        class,
        closeness: if title_whole {
            W_WHOLE_TITLE
        } else if used.first().is_some_and(Option::is_some) {
            W_TITLE_START
        } else {
            0.0
        },
        names_artist: names_artist && title_whole,
        in_title,
        unwanted_version: s.versions & !wanted != 0,
        by_version,
    }
}

/// Text class of one song for a query.
pub fn text_class(q: &Query, s: &SongText) -> TextClass {
    match_song(q, s).class
}

/// The query is the title of this song or album (with or without its artist), not merely the
/// name of the artist.
fn is_titled(q: &Query, s: &SongText) -> bool {
    match_song(q, s).class == TextClass::Full && !s.artist_names().any(|a| q.is_name(a))
}

// ---- ranking --------------------------------------------------------------------------------

/// What this device knows about one result.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Signals {
    /// Plays, each halved every month.
    pub plays: f32,
    pub liked: bool,
    pub listed: bool,
    pub downloaded: bool,
    /// Weight of the best artist, in decayed plays.
    pub artist: f32,
    /// Remembered choice of this result for this query (decayed count).
    pub chosen: f32,
    /// Blocked song or hidden artist: nothing above may lift it.
    pub muted: bool,
}

/// Why a result stands where it does, inside its text class.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tier {
    /// Picked for this query before: the only signal about this very query.
    Chosen,
    /// Played lately, liked, saved in a list or downloaded.
    Own,
    /// By an artist the user listens to.
    Artist,
    /// Nothing known: the provider's order stands.
    Other,
}

fn artist_score(weight: f32) -> f32 {
    (weight.max(0.0).ln_1p() / ARTIST_FULL_WEIGHT.ln_1p()).min(1.0)
}

impl Signals {
    fn tier(&self) -> Tier {
        if self.muted {
            Tier::Other
        } else if self.chosen >= CHOICE_MIN {
            Tier::Chosen
        } else if self.liked || self.listed || self.downloaded || self.plays >= OWN_MIN_PLAYS {
            Tier::Own
        } else if self.artist >= ARTIST_MIN_WEIGHT {
            Tier::Artist
        } else {
            Tier::Other
        }
    }

    pub(crate) fn score(&self) -> f32 {
        let flag = |on: bool, w: f32| if on { w } else { 0.0 };
        flag(self.liked, W_LIKED)
            + flag(self.listed, W_LISTED)
            + flag(self.downloaded, W_DOWNLOADED)
            + W_PLAYS * self.plays.max(0.0).ln_1p()
            + W_ARTIST * artist_score(self.artist)
    }
}

/// One result to place. `base` is its place before personalization.
#[derive(Debug, Clone, Copy)]
pub struct Candidate<'a> {
    pub text: &'a SongText,
    pub signals: Signals,
    pub base: usize,
}

/// Place of a result; smaller is better.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Place {
    pub class: TextClass,
    pub tier: Tier,
    unwanted_version: bool,
    /// A favourite with the typed words inside a longer title: before the songs of that very
    /// title by artists the user does not know, after everything else of that title.
    favorite: bool,
    score: f32,
    base: usize,
}

impl Place {
    fn compare(&self, o: &Place) -> Ordering {
        let group = |p: &Place| {
            if p.favorite {
                (TextClass::Full, Tier::Other, false)
            } else {
                (p.class, p.tier, true)
            }
        };
        group(self)
            .cmp(&group(o))
            .then(self.unwanted_version.cmp(&o.unwanted_version))
            .then(o.score.total_cmp(&self.score))
            .then(self.base.cmp(&o.base))
    }
}

/// Orders songs for a query: indices into `songs`, best first, each with its place.
pub fn rank_songs(q: &Query, songs: &[Candidate<'_>]) -> Vec<(usize, Place)> {
    let matches: Vec<TextMatch> = songs.iter().map(|c| match_song(q, c.text)).collect();
    // "Lodos Mira" names a singer when a song "Lodos" by Mira is among the results; an upload
    // whose title merely spells out both words is then not the song itself.
    let named: Vec<(&str, usize, bool)> = songs
        .iter()
        .zip(&matches)
        .filter(|(_, m)| m.class == TextClass::Full && m.names_artist)
        .flat_map(|(c, _)| {
            let known = c.signals.artist >= ARTIST_MIN_WEIGHT && !c.signals.muted;
            c.text.artist_names().map(move |a| (a, c.base, known))
        })
        .collect();
    // "Live Forever" is a title when a song is called that; a live take of "Forever" is then not
    // what was typed. ("Lodos live" has no such song, so the live take is meant.)
    let spelled_out = matches
        .iter()
        .any(|m| m.class == TextClass::Full && !m.by_version);
    // Without knowing that singer a whole title keeps its class only when it is clearly a title
    // of its own: several artists recorded it, or the user has it ("Kara Sevda" is a song even
    // though somebody called Sevda sings one called "Kara").
    let titled: HashSet<(&str, &str)> = songs
        .iter()
        .zip(&matches)
        .filter(|(_, m)| m.class == TextClass::Full && !m.names_artist)
        .map(|(c, _)| (c.text.title(), c.text.first_artist()))
        .collect();
    // The part of the singer's name that was typed ("lodos mira" for Mira Solen).
    let singer_words = |name: &'_ str| {
        name.split(' ')
            .filter(|w| q.words.iter().any(|x| x == w))
            .map(str::to_string)
            .collect::<Vec<_>>()
            .into_iter()
    };
    let is_upload = |c: &Candidate<'_>| {
        let title: Vec<&str> = c.text.title_words().collect();
        // Several singers recorded it: a title, also for somebody who listens to the singer.
        let recorded = titled.iter().filter(|(t, _)| *t == c.text.title()).count() > 1;
        let own = c.signals.tier() <= Tier::Own;
        named.iter().any(|(name, base, known)| {
            !recorded
                && (*known || *base < c.base || !own)
                && singer_words(name).count() > 0
                && singer_words(name).count() < title.len()
                && singer_words(name).all(|w| title.contains(&w.as_str()))
        })
    };
    // "mira" typed as an artist's name, or next to a title, is not a word of some other title.
    let artist_typed = songs.iter().zip(&matches).any(|(c, m)| {
        m.class == TextClass::Full
            && (m.names_artist || c.text.artist_names().any(|a| q.is_name(a)))
    });
    let mut out: Vec<(usize, Place)> = songs
        .iter()
        .zip(&matches)
        .enumerate()
        .map(|(i, (c, m))| {
            let mut class = m.class;
            if class == TextClass::Full
                && (m.by_version && spelled_out || !m.names_artist && is_upload(c))
            {
                class = TextClass::Close;
            }
            let mut tier = c.signals.tier();
            if tier == Tier::Chosen {
                if c.signals.chosen >= CHOICE_SURE {
                    class = TextClass::Full;
                }
            } else if class == TextClass::Weak {
                // Listening never lifts a result that lacks a typed word.
                tier = Tier::Other;
            }
            let score = match tier {
                Tier::Chosen => c.signals.chosen,
                Tier::Own => c.signals.score() + m.closeness,
                Tier::Artist => c.signals.score() + m.closeness - RANK_STEP * c.base.min(50) as f32,
                Tier::Other => 0.0,
            };
            let place = Place {
                class,
                tier,
                unwanted_version: class != TextClass::Weak && m.unwanted_version,
                favorite: m.class == TextClass::Close
                    && m.in_title
                    && !m.unwanted_version
                    && !artist_typed
                    && tier == Tier::Own
                    && (c.signals.liked || c.signals.plays >= FAVORITE_MIN_PLAYS),
                score,
                base: c.base,
            };
            (i, place)
        })
        .collect();
    out.sort_by(|a, b| a.1.compare(&b.1));
    out
}

/// One entry of the artist, album or playlist section.
#[derive(Debug, Clone, Default)]
pub struct NamedItem {
    /// The name as the title; an album also carries its artists.
    pub text: SongText,
    /// The user's weight for the artist (or list owner).
    pub weight: f32,
    /// Remembered choice of this entry for this query.
    pub chosen: f32,
}

/// Orders one non-song section: the name decides first, then a remembered choice, then whether
/// the user listens to it, then the provider.
pub fn rank_named(q: &Query, items: &[NamedItem]) -> Vec<usize> {
    let mut out: Vec<(usize, TextClass, bool, f32)> = items
        .iter()
        .enumerate()
        .map(|(i, it)| {
            let class = if it.chosen >= CHOICE_SURE {
                TextClass::Full
            } else {
                match_song(q, &it.text).class
            };
            let known = it.weight >= ARTIST_MIN_WEIGHT && class != TextClass::Weak;
            let weight = if known { it.weight } else { 0.0 };
            (i, class, it.chosen >= CHOICE_MIN, weight)
        })
        .collect();
    out.sort_by(|a, b| {
        a.1.cmp(&b.1)
            .then(b.2.cmp(&a.2))
            .then(b.3.total_cmp(&a.3))
            .then(a.0.cmp(&b.0))
    });
    out.into_iter().map(|o| o.0).collect()
}

/// The section whose first entry answers the query best.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TopKind {
    #[default]
    None,
    Song,
    Artist,
    Album,
    Playlist,
}

/// Decides what "Best result" shows. `songs` are the ranked songs (best first); the others are
/// the first entries of their ranked sections.
pub fn pick_top(
    q: &Query,
    songs: &[(&SongText, Place)],
    artist: Option<&NamedItem>,
    album: Option<&NamedItem>,
    playlist: Option<&NamedItem>,
) -> TopKind {
    // What was picked for this query before.
    let song_choice = songs
        .iter()
        .filter(|(_, p)| p.tier == Tier::Chosen)
        .map(|(_, p)| p.score)
        .fold(0.0, f32::max);
    let other_choice = [
        (artist, TopKind::Artist),
        (album, TopKind::Album),
        (playlist, TopKind::Playlist),
    ]
    .into_iter()
    .filter_map(|(e, kind)| e.map(|e| (e.chosen, kind)))
    .filter(|(c, _)| *c >= CHOICE_MIN && *c > song_choice)
    .max_by(|a, b| a.0.total_cmp(&b.0));
    if let Some((_, kind)) = other_choice {
        return kind;
    }
    if song_choice >= CHOICE_MIN {
        return TopKind::Song;
    }
    if let Some(a) = artist.filter(|a| q.is_name(a.text.title())) {
        // Artist or song? Many one-word titles are also somebody's stage name, so the results
        // vote: songs by that artist against songs with that title. A song of the user with
        // that title keeps its place; an artist the user knows wins over strangers' songs.
        let window = &songs[..songs.len().min(TOP_WINDOW)];
        let by = window
            .iter()
            .filter(|(t, _)| t.artist_names().any(|n| n == a.text.title()))
            .count();
        let titled = window.iter().filter(|(t, _)| is_titled(q, t)).count();
        let own_song = songs
            .first()
            .is_some_and(|(t, p)| p.tier <= Tier::Own && is_titled(q, t));
        let known = a.weight >= ARTIST_MIN_WEIGHT;
        if by > titled && (known || !own_song) || known && !own_song {
            return TopKind::Artist;
        }
    }
    // The title song of an album usually shares its name; the song is meant then, unless the
    // word "album" was typed.
    if album.is_some_and(|a| is_titled(q, &a.text))
        && (q.wants_album || !songs.iter().any(|(_, p)| p.class == TextClass::Full))
    {
        return TopKind::Album;
    }
    if !songs.is_empty() {
        TopKind::Song
    } else if artist.is_some() {
        TopKind::Artist
    } else if album.is_some() {
        TopKind::Album
    } else if playlist.is_some() {
        TopKind::Playlist
    } else {
        TopKind::None
    }
}

/// `fresh` without the songs already in `shown` (same id or same song), in order: later results
/// are appended below rows the user is already looking at.
pub fn new_songs(shown: &[Track], fresh: Vec<Track>) -> Vec<Track> {
    let mut ids: HashSet<(String, String)> = shown
        .iter()
        .map(|t| (t.provider.clone(), t.id.clone()))
        .collect();
    let texts: Vec<SongText> = shown.iter().map(SongText::of).collect();
    fresh
        .into_iter()
        .filter(|t| {
            let text = SongText::of(t);
            ids.insert((t.provider.clone(), t.id.clone()))
                && !texts.iter().any(|s| s.same_song(&text))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song(title: &str, artist: &str) -> SongText {
        SongText::new(title, [artist], None, None)
    }

    fn class(q: &str, title: &str, artist: &str) -> TextClass {
        match_song(&Query::new(q), &song(title, artist)).class
    }

    #[test]
    fn titles_are_reduced_to_the_song_itself() {
        let t = |s: &str| song(s, "Arda Velin").title.to_string();
        assert_eq!(t("Kırık Pusula (Official Video)"), "kirik pusula");
        assert_eq!(t("Kırık Pusula Official Video"), "kirik pusula");
        assert_eq!(
            t("Arda Velin - Kırık Pusula [Official Audio]"),
            "kirik pusula"
        );
        assert_eq!(t("Kırık Pusula (feat. Mira Solen)"), "kirik pusula");
        assert_eq!(t("Kırık Pusula ft. Mira Solen"), "kirik pusula");
        assert_eq!(t("Kırık Pusula (Canlı)"), "kirik pusula");
        assert_eq!(t("Kırık Pusula Remix"), "kirik pusula");
        assert_eq!(t("Kırık Pusula - 2011 Remastered"), "kirik pusula");
        // Words that are the title itself stay.
        assert_eq!(t("Canlı"), "canli");
        assert_eq!(t("Remix"), "remix");
        assert_eq!(t("Live Forever"), "live forever");
        assert_eq!(t("Arda Velin (Official Video)"), "arda velin");
        assert_eq!(t("(Kuzey) Rüzgarı"), "ruzgari kuzey");
        assert_eq!(t("My Official Story"), "my official story");
        assert_eq!(t("Kırık Pusula Official Remix"), "kirik pusula");
        assert_eq!(t("Kırık Pusula Sped Up"), "kirik pusula");
        assert_eq!(t("Kırık Pusula (Slowed + Reverb)"), "kirik pusula");
        assert_eq!(t("Speed Up"), "speed up");
        assert_eq!(t("My Official Music"), "my official music");
        assert_eq!(t("Kırık Pusula Official Music Video"), "kirik pusula");
        assert_eq!(t("Kırık Pusula Resmi Video"), "kirik pusula");
        assert_eq!(t("Kırık Pusula Acoustic Version"), "kirik pusula");
        assert_eq!(t("Kırık Pusula Slowed and Reverb"), "kirik pusula");
        let of = |album: &str| SongText::new("Lodos", ["Mira"], Some(album), None).versions;
        assert_eq!(of("Live at Izmir"), V_LIVE);
        assert_eq!(of("Konser Kayıtları"), V_LIVE);
        assert_eq!(of("Live Your Life"), 0);
        assert_eq!(t("!!!"), "");
    }

    #[test]
    fn text_classes_follow_intent() {
        for (q, title, artist, want) in [
            ("lodos", "Lodos", "X", TextClass::Full),
            ("LODOS mira", "Lodos", "Mira", TextClass::Full),
            ("mira lodos", "Lodos", "Mira", TextClass::Full),
            ("lodos mira", "Lodos", "Başkası", TextClass::Weak),
            ("lodos", "Lodos Vakti", "X", TextClass::Close),
            ("lod", "Lodos", "X", TextClass::Close),
            ("ldoos", "Lodos", "X", TextClass::Near),
            ("mira", "Lodos", "Mira", TextClass::Full),
            ("mira", "Lodos", "Mira Solen", TextClass::Close),
            ("ucurtma", "Uçurtma", "X", TextClass::Full),
            ("birtanem", "Bir Tanem", "X", TextClass::Full),
            ("bir tanem", "Birtanem", "X", TextClass::Full),
            ("lodos şarkısı", "Lodos", "X", TextClass::Full),
            ("Mira'nın lodos", "Lodos", "Mira", TextClass::Full),
            ("kuzu", "Kuzu Kuzu", "X", TextClass::Close),
            ("lodos remix", "Lodos (Remix)", "X", TextClass::Full),
            ("lodos remix", "Lodos", "X", TextClass::Weak),
            ("lodos canlı", "Lodos (Live)", "X", TextClass::Full),
            ("lodos sped up", "Lodos Sped Up", "X", TextClass::Full),
            ("lodos sped up", "Lodos", "X", TextClass::Weak),
            (
                "lodos dj ali remix",
                "Lodos (Dj Ali Remix)",
                "X",
                TextClass::Full,
            ),
            (
                "lodos dj ali remix",
                "Lodos (Dj Veli Remix)",
                "X",
                TextClass::Weak,
            ),
            ("bir tanem şarkısı", "Birtanem", "X", TextClass::Full),
            ("birtanem'in", "Bir Tanem", "X", TextClass::Full),
            ("birtanem ozan", "Bir Tanem", "Ozan", TextClass::Full),
            ("м", "Мост", "X", TextClass::Weak),
            ("мо", "Мост", "X", TextClass::Close),
            ("夜", "夜の港", "X", TextClass::Weak),
        ] {
            assert_eq!(class(q, title, artist), want, "{q} / {title} / {artist}");
        }
    }

    #[test]
    fn album_words_help_only_below_the_title() {
        let s = SongText::new("Lodos", ["Mira"], Some("Karma"), None);
        assert_eq!(match_song(&Query::new("karma"), &s).class, TextClass::Album);
        assert_eq!(match_song(&Query::new("karmo"), &s).class, TextClass::Weak);
    }

    #[test]
    fn typos_are_small_and_never_cross_short_words() {
        for (a, b, ok) in [
            ("simarik", "simarki", true),
            ("pusla", "pusula", true),
            ("para", "yara", false),
            ("ask", "asi", false),
            ("ruzgarlar", "ruzgralra", true),
            ("deniz", "derin", false),
            ("1984", "1985", false),
            // Two letters more, eight bytes more.
            ("𠀀𠀁𠀂𠀃𠀄𠀅𠀆𠀇", "𠀀𠀁𠀂𠀃𠀄𠀅𠀆𠀇𠀈𠀉", true),
        ] {
            assert_eq!(is_typo(a, b), ok, "{a} / {b}");
        }
    }

    #[test]
    fn the_same_song_under_another_id_but_not_another_version() {
        let s = |t: &str, a: &str, d: u64| SongText::new(t, [a], None, Some(d));
        let base = s("Lodos", "Mira", 200_000);
        assert!(base.same_song(&s("Lodos (Official Video)", "Mira", 206_000)));
        assert!(base.same_song(&s("Mira - Lodos", "Mira", 200_000)));
        assert!(!base.same_song(&s("Lodos (Canlı)", "Mira", 200_000)));
        assert!(!base.same_song(&s("Lodos Remix", "Mira", 200_000)));
        assert!(!base.same_song(&s("Lodos (Cover)", "Mira", 200_000)));
        assert!(!base.same_song(&s("Lodos", "Başkası", 200_000)));
        assert!(!base.same_song(&s("Lodos", "Mira", 260_000)));
        // A clip may be longer; an unmarked take may not.
        assert!(base.same_song(&s("Lodos (Official Video)", "Mira", 240_000)));
        for other in [
            "Lodos (Official Video) (Dj Ali Remix)",
            "Lodos Official Remix",
            "Lodos Sped Up",
            "Lodos (Slowed)",
            "Lodos (feat. Arda)",
        ] {
            assert!(!base.same_song(&s(other, "Mira", 200_000)), "{other}");
        }
        for (a, b) in [
            ("Lodos (Dj Ali Remix)", "Lodos (Dj Veli Remix)"),
            ("Lodos (Live in Izmir)", "Lodos (Live in Ankara)"),
            ("Lodos (Canlı 2019)", "Lodos (Canlı 2021)"),
        ] {
            assert!(!s(a, "Mira", 200_000).same_song(&s(b, "Mira", 200_000)));
        }
        assert!(s("Lodos (Live at Izmir)", "Mira", 1_000).same_song(&s(
            "Lodos (İzmir Canlı)",
            "Mira",
            1_000
        )));
        // The guest in the title or in the artist list is the same guest.
        let duet = SongText::new("Lodos", ["Mira", "Arda"], None, Some(200_000));
        assert!(duet.same_song(&s("Lodos (feat. Arda)", "Mira", 200_000)));
        // One name missing from a list: only when the lengths are practically equal.
        assert!(!duet.same_song(&s("Lodos", "Mira", 201_000)), "solo");
        assert!(!duet.same_song(&s("Lodos", "Mira", 209_000)));
        // A clip of the channel of one of them lacks the other name.
        assert!(duet.same_song(&s("Lodos (Official Video)", "Mira", 215_000)));
        assert!(!duet.same_song(&s("Lodos (Official Video)", "Umay", 200_000)));
        assert!(!duet.same_song(&song("Lodos", "Mira")));
    }

    fn order(q: &str, songs: &[(&str, &str, Signals)]) -> Vec<usize> {
        let texts: Vec<SongText> = songs.iter().map(|(t, a, _)| song(t, a)).collect();
        let cands: Vec<Candidate> = songs
            .iter()
            .zip(&texts)
            .enumerate()
            .map(|(base, ((_, _, signals), text))| Candidate {
                text,
                signals: *signals,
                base,
            })
            .collect();
        rank_songs(&Query::new(q), &cands)
            .into_iter()
            .map(|(i, _)| i)
            .collect()
    }

    fn plays(n: f32) -> Signals {
        Signals {
            plays: n,
            artist: n,
            ..Default::default()
        }
    }

    const NONE: Signals = Signals {
        plays: 0.0,
        liked: false,
        listed: false,
        downloaded: false,
        artist: 0.0,
        chosen: 0.0,
        muted: false,
    };

    #[test]
    fn own_song_then_loved_artist_then_provider() {
        let artist = Signals {
            artist: 30.0,
            ..NONE
        };
        let got = order(
            "lodos",
            &[
                ("Lodos", "A", NONE),
                ("Lodos", "B", artist),
                ("Lodos", "C", plays(1.0)),
                ("Lodos", "D", NONE),
            ],
        );
        assert_eq!(got, [2, 1, 0, 3]);
        // One play long ago (a slip) does not outrank a loved artist.
        let got = order(
            "lodos",
            &[("Lodos", "A", plays(0.05)), ("Lodos", "B", artist)],
        );
        assert_eq!(got, [1, 0]);
    }

    #[test]
    fn a_title_with_its_letters_apart_is_found_as_typed() {
        use TextClass::*;
        // With and without a wider gap between the words in the source.
        for title in ["S E V M E M İ Ş  G İ B İ", "S E V M E M İ Ş G İ B İ"] {
            for (q, want) in [
                ("sevmemiş gibi", Full),
                ("sevmemisgibi", Full),
                ("s e v m e m i ş  g i b i", Full),
                ("s e v m e m i ş g i b i", Full),
                ("sevmemiş gibi mira", Full),
                ("mira sevmemiş gibi", Full),
                ("sevmemis", Close),
                ("sevmemis gi", Close),
                ("sevmemis gbi", Near),
                ("sevmemis gbi mira", Near),
                ("sevmemis dün", Weak),
                ("gelmemis gece", Weak),
            ] {
                assert_eq!(class(q, title, "Mira"), want, "{q} / {title}");
            }
        }
        // Names that are only letters, written either way on either side.
        for (apart, joined) in [
            ("A B C", "abc"),
            ("Y.M.C.A.", "ymca"),
            ("R E M", "rem"),
            ("M I A", "mia"),
        ] {
            for title in [apart, joined] {
                for q in [apart, joined, &apart.to_lowercase()] {
                    assert_eq!(class(q, title, "Umay"), Full, "{q} / {title}");
                    assert_eq!(class(q, "Lodos", title), Full, "{q} by {title}");
                }
            }
        }
        // The user's song comes before strangers' when a letter is missing, too.
        let liked = Signals {
            liked: true,
            ..NONE
        };
        let got = order(
            "sevmemis gbi",
            &[
                ("Sevmemiş Gibi", "A", NONE),
                ("Sevmemiş Gibi (Remix)", "B", NONE),
                ("S E V M E M İ Ş  G İ B İ", "C", liked),
                ("S E V M E M İ Ş G İ B İ", "D", liked),
            ],
        );
        assert_eq!(got[..2], [2, 3]);
    }

    #[test]
    fn a_missing_letter_in_a_short_word_next_to_the_right_word() {
        use TextClass::*;
        for (q, title, want) in [
            ("sevmemis gbi", "Sevmemiş Gibi", Near),
            // Alone, or with another first letter or a changed one, it is another word.
            ("gbi", "Gibi", Weak),
            ("sevmemis ibi", "Sevmemiş Gibi", Weak),
            ("sevmemis gun", "Sevmemiş Gül", Weak),
            ("dun gbi", "Sevmemiş Gibi", Weak),
        ] {
            assert_eq!(class(q, title, "Mira"), want, "{q} / {title}");
        }
    }

    #[test]
    fn a_favorite_with_the_words_in_its_title_comes_before_strangers() {
        let liked = Signals {
            liked: true,
            ..NONE
        };
        let known = Signals {
            artist: 30.0,
            ..NONE
        };
        let got = order(
            "sansim",
            &[
                ("Şansım", "A", NONE),
                ("Şansım", "B", NONE),
                ("Bir Şansım Daha Olsa", "C", liked),
                ("Şansım Yok", "D", plays(5.0)),
                ("Şansım", "E", known),
                ("Şansım Var", "F", plays(1.0)),
                ("Şansımız", "G", liked),
                ("Şansım Dönsün (Remix)", "H", liked),
            ],
        );
        // The very title by a known artist, the favourites, strangers, then the rest.
        assert_eq!(got[0], 4);
        assert!(got[1..3].contains(&2) && got[1..3].contains(&3), "{got:?}");
        assert_eq!(got[3..5], [0, 1]);
        // The typed name is an artist's.
        let got = order(
            "mira",
            &[("Lodos", "Mira", NONE), ("Mira Dağı", "C", liked)],
        );
        assert_eq!(got, [0, 1]);
    }

    #[test]
    fn listening_never_lifts_a_result_that_misses_a_word() {
        let got = order(
            "lodos mira",
            &[
                ("Lodos", "Mira", NONE),
                ("Lodos", "Başkası", plays(50.0)),
                ("Poyraz", "Mira", plays(50.0)),
            ],
        );
        assert_eq!(got[0], 0);
        let got = order(
            "xyz qwe",
            &[("Lodos", "A", NONE), ("Poyraz", "B", plays(50.0))],
        );
        assert_eq!(got, [0, 1]);
    }

    #[test]
    fn muted_results_get_no_boost() {
        let muted = Signals {
            liked: true,
            chosen: 5.0,
            muted: true,
            ..plays(50.0)
        };
        assert_eq!(
            order("lodos", &[("Lodos", "A", NONE), ("Lodos", "B", muted)]),
            [0, 1]
        );
    }

    #[test]
    fn one_choice_leads_its_class_and_a_repeated_one_leads_all() {
        let list = |chosen: f32| {
            order(
                "lodos",
                &[
                    ("Lodos", "A", NONE),
                    ("Lodos Vakti", "B", NONE),
                    ("Lodos Vakti", "C", Signals { chosen, ..NONE }),
                ],
            )
        };
        assert_eq!(list(1.0), [0, 2, 1]);
        assert_eq!(list(2.0), [2, 0, 1]);
        assert_eq!(list(0.05), [0, 1, 2]);
    }

    #[test]
    fn an_unknown_singer_named_in_the_query_wins_unless_the_words_are_a_title() {
        let songs = [
            ("Poyraz Umay", "Depo", NONE),
            ("Poyraz", "Selim", NONE),
            ("Poyraz", "Umay", NONE),
        ];
        assert_eq!(order("poyraz umay", &songs)[0], 2);
        let songs = [
            ("Kara Sevda", "Naz", NONE),
            ("Kara Sevda", "Bora", NONE),
            ("Kara", "Sevda", NONE),
        ];
        assert_eq!(order("kara sevda", &songs), [0, 1, 2]);
        // The same when the user listens to Sevda: two singers recorded it, it is a title.
        let known = Signals {
            artist: 9.0,
            ..NONE
        };
        let songs = [
            ("Kara Sevda", "Naz", plays(2.0)),
            ("Kara Sevda", "Bora", NONE),
            ("Kara", "Sevda", known),
        ];
        assert_eq!(order("kara sevda", &songs)[0], 0);
        // Only the first name of the singer was typed.
        let songs = [("Lodos Mira", "Depo", NONE), ("Lodos", "Mira Solen", NONE)];
        assert_eq!(order("lodos mira", &songs), [1, 0]);
    }

    #[test]
    fn an_upload_that_spells_out_the_artist_is_not_the_song() {
        let got = order(
            "lodos mira",
            &[
                ("Lodos", "Mira", plays(3.0)),
                ("Lodos Mira", "Yükleyici", plays(4.0)),
            ],
        );
        assert_eq!(got, [0, 1]);
    }

    #[test]
    fn a_version_word_that_is_a_title_word_means_the_title() {
        let songs = [
            ("Forever (Live)", "A", plays(9.0)),
            ("Live Forever", "B", NONE),
        ];
        assert_eq!(order("live forever", &songs), [1, 0]);
        let songs = [("Lodos", "A", plays(9.0)), ("Lodos (Live)", "A", NONE)];
        assert_eq!(order("lodos live", &songs), [1, 0]);
    }

    #[test]
    fn later_results_do_not_repeat_shown_songs() {
        let t = |id: &str, title: &str| Track {
            provider: "p".into(),
            id: id.into(),
            title: title.into(),
            artists: vec![flowy_plugin_api::ArtistRef {
                id: None,
                name: "Mira".into(),
            }],
            album: None,
            duration_ms: None,
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        };
        let shown = [t("1", "Lodos"), t("2", "Poyraz")];
        let fresh = vec![
            t("2", "Poyraz"),
            t("9", "Lodos (Official Video)"),
            t("3", "Lodos (Canlı)"),
            t("3", "Lodos (Canlı)"),
        ];
        let ids: Vec<String> = new_songs(&shown, fresh).into_iter().map(|t| t.id).collect();
        assert_eq!(ids, ["3"]);
    }
}
