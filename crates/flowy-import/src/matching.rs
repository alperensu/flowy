//! Text normalisation and candidate scoring for Spotify -> YouTube Music matching.

use flowy_plugin_api::Track;

use crate::types::SourceTrack;

/// Folds one character: Turkish letters and common Latin diacritics to ASCII,
/// lowercase. `İ`, `I` and `ı` all become `i` (lowercasing `İ` would leave U+0307).
fn fold_char(c: char) -> Option<char> {
    let f = match c {
        'İ' | 'I' | 'ı' | 'Í' | 'í' | 'Ì' | 'ì' | 'Î' | 'î' | 'Ï' | 'ï' => 'i',
        'Ş' | 'ş' | 'Š' | 'š' | 'Ś' | 'ś' => 's',
        'Ğ' | 'ğ' => 'g',
        'Ü' | 'ü' | 'Ú' | 'ú' | 'Ù' | 'ù' | 'Û' | 'û' => 'u',
        'Ö' | 'ö' | 'Ó' | 'ó' | 'Ò' | 'ò' | 'Ô' | 'ô' | 'Õ' | 'õ' | 'Ø' | 'ø' => 'o',
        'Ç' | 'ç' | 'Ć' | 'ć' | 'Č' | 'č' => 'c',
        'Á' | 'á' | 'À' | 'à' | 'Â' | 'â' | 'Ä' | 'ä' | 'Ã' | 'ã' | 'Å' | 'å' => 'a',
        'É' | 'é' | 'È' | 'è' | 'Ê' | 'ê' | 'Ë' | 'ë' => 'e',
        'Ñ' | 'ñ' => 'n',
        'Ý' | 'ý' | 'ÿ' => 'y',
        'Ž' | 'ž' | 'Ź' | 'ź' | 'Ż' | 'ż' => 'z',
        'ß' => 's',
        '&' => return Some('&'),
        c if c.is_alphanumeric() => c.to_lowercase().next().unwrap_or(c),
        _ => return None,
    };
    Some(f)
}

/// Lowercase, Turkish-aware folded text with punctuation turned into single spaces.
/// `&` is spelled out as "and" so "Simon & Garfunkel" == "Simon and Garfunkel".
pub fn normalize(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut space = true;
    for c in s.chars() {
        // Combining diacritics (NFD input such as "e\u{301}") are dropped so the base
        // letter stays in its word; precomposed letters are folded by `fold_char`.
        if ('\u{300}'..='\u{36f}').contains(&c) {
            continue;
        }
        match fold_char(c) {
            Some('&') => {
                if !space {
                    out.push(' ');
                }
                out.push_str("and ");
                space = true;
            }
            Some(f) => {
                out.push(f);
                space = false;
            }
            None => {
                if !space {
                    out.push(' ');
                    space = true;
                }
            }
        }
    }
    out.trim_end().to_string()
}

/// Version markers that make a recording different; checked in titles only (an artist
/// may legitimately be called "Live" or "Tribute").
const MARKERS: &[&str] = &[
    "live",
    "canli",
    "remix",
    "acoustic",
    "akustik",
    "instrumental",
    "karaoke",
    "cover",
    "sped up",
    "speed up",
    "slowed",
    "nightcore",
    "daycore",
    "8d",
    "reverb",
    "bass boosted",
    "lofi",
    "lo fi",
    "mashup",
    "re recorded",
    "rerecorded",
    "originally performed",
    "made popular",
    "in the style of",
    "tribute",
];

/// Multi-word markers that also count when they appear in an artist name
/// ("Done Again (In The Style of ...)", "Karaoke Hits"). Single words such as "live"
/// or "cover" are never read from artist names: bands can be called that.
const ARTIST_MARKERS: &[&str] = &[
    "in the style of",
    "originally performed",
    "made popular",
    "karaoke",
    "tribute to",
];

fn artist_markers(names: &[String]) -> Vec<&'static str> {
    let joined = format!(" {} ", names.join(" | "));
    ARTIST_MARKERS
        .iter()
        .copied()
        .filter(|m| joined.contains(&format!(" {m} ")))
        .collect()
}

/// Title markers plus multi-word markers found in artist names, deduplicated.
fn all_markers(norm_title: &str, norm_artists: &[String]) -> Vec<&'static str> {
    let mut m = markers(norm_title);
    for x in artist_markers(norm_artists) {
        if !m.contains(&x) {
            m.push(x);
        }
    }
    m
}

fn markers(norm: &str) -> Vec<&'static str> {
    let padded = format!(" {norm} ");
    MARKERS
        .iter()
        .copied()
        .filter(|m| padded.contains(&format!(" {m} ")))
        .collect()
}

/// Words that never distinguish one recording from another.
const NOISE: &[&str] = &[
    "official",
    "video",
    "audio",
    "lyric",
    "lyrics",
    "music",
    "musicvideo",
    "hd",
    "hq",
    "4k",
    "remaster",
    "remastered",
    "version",
    "mv",
    "visualizer",
    "edit",
    "radio",
    "single",
    "album",
    "original",
    "mono",
    "stereo",
    "explicit",
    "clean",
    "deluxe",
    "edition",
    "bonus",
    "track",
    "soundtrack",
    "ost",
    "digital",
    "the",
];

/// Segment prefixes that only credit people or a source work.
const CREDIT_PREFIXES: &[&str] = &[
    "feat",
    "ft",
    "featuring",
    "with",
    "from",
    "prod",
    "produced",
];

/// Tokens that make a bracket part significant (part numbers, volumes).
const PART_WORDS: &[&str] = &[
    "part", "pt", "vol", "volume", "chapter", "chap", "act", "ii", "iii", "iv", "vi", "vii",
    "viii", "ix",
];

fn tokens(s: &str) -> Vec<&str> {
    s.split(' ').filter(|t| !t.is_empty()).collect()
}

fn is_year(t: &str) -> bool {
    t.len() == 4
        && (t.starts_with("19") || t.starts_with("20"))
        && t.bytes().all(|b| b.is_ascii_digit())
}

fn is_artist_segment(seg: &str, artists: &[String]) -> bool {
    !seg.is_empty() && artists.iter().any(|a| a == seg)
}

fn is_noise_segment(seg: &str, artists: &[String]) -> bool {
    let t = tokens(seg);
    let Some(first) = t.first() else {
        return true;
    };
    CREDIT_PREFIXES.contains(first)
        || t.iter().all(|w| NOISE.contains(w) || is_year(w))
        || is_artist_segment(seg, artists)
}

/// Cuts a "feat ..." tail from a normalised main title.
fn strip_feat(norm: &str) -> String {
    let padded = format!(" {norm} ");
    let mut cut = padded.len();
    for kw in [" feat ", " ft ", " featuring "] {
        if let Some(i) = padded.find(kw)
            && i > 0
        {
            cut = cut.min(i);
        }
    }
    padded[..cut].trim().to_string()
}

const DASHES: [&str; 3] = [" - ", " – ", " — "];

/// A title split into its main part and its significant extra parts (brackets and
/// " - ..." suffixes that are not credits, remaster notes or video noise).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TitleParts {
    pub main: String,
    pub subs: Vec<String>,
}

impl TitleParts {
    pub fn core(&self) -> String {
        let mut s = self.main.clone();
        for p in &self.subs {
            s.push(' ');
            s.push_str(p);
        }
        s
    }
}

/// Splits a raw title. `artists` (normalised) lets "Artist - Title" uploads drop the
/// artist part.
pub fn split_title(raw: &str, artists: &[String]) -> TitleParts {
    let mut outside = String::with_capacity(raw.len());
    let mut groups: Vec<String> = vec![];
    let mut depth = 0u32;
    for c in raw.chars() {
        match c {
            '(' | '[' | '{' => {
                if depth == 0 {
                    groups.push(String::new());
                    outside.push(' ');
                }
                depth += 1;
            }
            ')' | ']' | '}' if depth > 0 => depth -= 1,
            _ if depth == 0 => outside.push(c),
            _ => {
                if let Some(g) = groups.last_mut() {
                    g.push(c);
                }
            }
        }
    }
    let mut parts: Vec<String> = vec![outside];
    for d in DASHES {
        parts = parts
            .iter()
            .flat_map(|p| p.split(d).map(str::to_string).collect::<Vec<_>>())
            .collect();
    }
    let mut parts: Vec<String> = parts
        .iter()
        .map(|p| normalize(p))
        .filter(|p| !p.is_empty())
        .collect();
    if parts.len() >= 2
        && let Some(i) = parts.iter().position(|p| is_artist_segment(p, artists))
    {
        parts.remove(i);
    }
    let mut subs: Vec<String> = vec![];
    let mut main = String::new();
    for (i, p) in parts.iter().enumerate() {
        if i == 0 {
            main = strip_feat(p);
        } else if !is_noise_segment(p, artists) {
            subs.push(p.clone());
        }
    }
    for g in &groups {
        let n = normalize(g);
        if !is_noise_segment(&n, artists) {
            subs.push(n);
        }
    }
    if main.is_empty() && !subs.is_empty() {
        main = subs.remove(0);
    }
    TitleParts { main, subs }
}

/// A bracket part that can be missing on one side without changing the song
/// (a subtitle such as "Are Made of This"), unlike "Part 2" or "Live".
fn is_plain_subtitle(sub: &str) -> bool {
    markers(sub).is_empty()
        && !tokens(sub)
            .iter()
            .any(|t| PART_WORDS.contains(t) || t.bytes().all(|b| b.is_ascii_digit()))
}

/// Near-equal titles: same main part, and any part present on only one side is a
/// plain subtitle.
pub fn titles_equal(a: &TitleParts, b: &TitleParts) -> bool {
    if a.main.is_empty() {
        return false;
    }
    if a.main != b.main {
        // "Eyşan Unutamıyorum" and "Eyşan (Unutamıyorum)": same words, different bracket.
        return a.core() == b.core();
    }
    let only_a = a.subs.iter().filter(|s| !b.subs.contains(s));
    let only_b = b.subs.iter().filter(|s| !a.subs.contains(s));
    only_a.chain(only_b).all(|s| is_plain_subtitle(s))
}

/// Similarity of two normalised titles in `0.0..=1.0` for ranking (token Dice with a
/// containment bonus). Confidence additionally needs [`titles_equal`].
pub fn title_similarity(src: &str, cand: &str) -> f32 {
    if src.is_empty() || cand.is_empty() {
        return 0.0;
    }
    if src == cand {
        return 1.0;
    }
    let a = tokens(src);
    let b = tokens(cand);
    let common = a.iter().filter(|t| b.contains(t)).count() as f32;
    let dice = 2.0 * common / (a.len() + b.len()) as f32;
    let contained = a.iter().all(|t| b.contains(t));
    if contained { dice.max(0.85) } else { dice }
}

/// How well one source artist appears in a candidate, on whole words: 1.0 as a listed
/// artist, 0.85 inside a listed name ("Tarkan - Topic", "TarkanVEVO", or "Bob Marley"
/// for "Bob Marley & The Wailers"), 0.7 only inside the title (video uploads).
fn artist_hit(a: &str, cand_names: &[String], cand_title: &str) -> f32 {
    let word = format!(" {a} ");
    let a_ns = a.replace(' ', "");
    if cand_names.iter().any(|c| c == a) {
        1.0
    } else if cand_names.iter().any(|c| {
        let c_ns = c.replace(' ', "");
        format!(" {c} ").contains(&word)
            || c_ns == a_ns
            || c_ns == format!("{a_ns}vevo")
            || c_ns == format!("{a_ns}official")
            || (c.len() >= 4 && word.starts_with(&format!(" {c} ")))
    }) {
        0.85
    } else if format!(" {cand_title} ").contains(&word) {
        0.7
    } else {
        0.0
    }
}

/// Source artists found in the candidate, weighted towards the primary artist.
pub fn artist_score(src: &[String], cand: &Track) -> f32 {
    let src: Vec<String> = src
        .iter()
        .map(|a| normalize(a))
        .filter(|a| !a.is_empty())
        .collect();
    if src.is_empty() {
        return 0.5;
    }
    let cand_names: Vec<String> = cand.artists.iter().map(|a| normalize(&a.name)).collect();
    let cand_title = normalize(&cand.title);
    let hit = |a: &String| artist_hit(a, &cand_names, &cand_title);
    let primary = hit(&src[0]);
    if src.len() == 1 {
        return primary;
    }
    let others = src[1..].iter().map(hit).sum::<f32>() / (src.len() - 1) as f32;
    0.75 * primary + 0.25 * others
}

/// Duration agreement for ranking.
pub fn duration_score(src_ms: Option<u64>, cand_ms: Option<u64>) -> f32 {
    match (src_ms, cand_ms) {
        (Some(a), Some(b)) => match a.abs_diff(b) {
            0..=3_000 => 1.0,
            3_001..=7_000 => 0.8,
            7_001..=10_000 => 0.6,
            10_001..=20_000 => 0.3,
            _ => 0.0,
        },
        _ => 0.5,
    }
}

/// Confident matches need durations within this gap (when both are known).
pub const CONFIDENT_MAX_GAP_MS: u64 = 7_000;
/// Uncertain candidates need durations within this gap (when both are known).
pub const UNCERTAIN_MAX_GAP_MS: u64 = 20_000;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Score {
    pub total: f32,
    pub title: f32,
    pub artist: f32,
    pub duration: f32,
    /// Main title and significant parts agree.
    pub title_equal: bool,
    /// Live/remix/acoustic/... markers differ between the two titles.
    pub version_mismatch: bool,
    pub duration_gap_ms: Option<u64>,
}

pub fn score(src: &SourceTrack, cand: &Track) -> Score {
    let src_artists: Vec<String> = src.artists.iter().map(|a| normalize(a)).collect();
    let mut all_artists = src_artists.clone();
    all_artists.extend(cand.artists.iter().map(|a| normalize(&a.name)));
    let sp = split_title(&src.title, &src_artists);
    let cp = split_title(&cand.title, &all_artists);
    let title_equal = titles_equal(&sp, &cp);
    let src_full = normalize(&src.title);
    let cand_full = normalize(&cand.title);
    let title = if title_equal {
        1.0
    } else {
        title_similarity(&sp.core(), &cp.core()).max(title_similarity(&src_full, &cand_full))
    };
    let artist = artist_score(&src.artists, cand);
    let duration = duration_score(src.duration_ms, cand.duration_ms);
    let cand_artists: Vec<String> = cand.artists.iter().map(|a| normalize(&a.name)).collect();
    let sm = all_markers(&src_full, &src_artists);
    let cm = all_markers(&cand_full, &cand_artists);
    let mismatched = cm.iter().filter(|m| !sm.contains(m)).count()
        + sm.iter().filter(|m| !cm.contains(m)).count();
    let penalty = 0.25 * mismatched.min(2) as f32;
    let total = (0.5 * title + 0.3 * artist + 0.2 * duration - penalty).clamp(0.0, 1.0);
    let duration_gap_ms = match (src.duration_ms, cand.duration_ms) {
        (Some(a), Some(b)) => Some(a.abs_diff(b)),
        _ => None,
    };
    Score {
        total,
        title,
        artist,
        duration,
        title_equal,
        version_mismatch: mismatched > 0,
        duration_gap_ms,
    }
}

/// Thresholds for classifying the best candidate.
pub const MATCH_MIN: f32 = 0.75;
pub const UNCERTAIN_MIN: f32 = 0.45;

/// A confident match needs near-equal titles, the artist as a listed or channel name
/// (not only mentioned in a video title), the same version markers and a duration gap
/// of at most 7 s.
pub fn is_confident(s: &Score) -> bool {
    s.total >= MATCH_MIN
        && s.title_equal
        && s.artist >= 0.75
        && !s.version_mismatch
        && s.duration_gap_ms.is_none_or(|g| g <= CONFIDENT_MAX_GAP_MS)
}

/// Worth offering as an uncertain match.
pub fn is_plausible(s: &Score) -> bool {
    s.total >= UNCERTAIN_MIN && s.duration_gap_ms.is_none_or(|g| g <= UNCERTAIN_MAX_GAP_MS)
}

/// Search query: the original title (diacritics kept) without bracket parts, a
/// " - ..." suffix or a "feat." tail, followed by the primary artist.
pub fn query_for(src: &SourceTrack) -> String {
    let mut outside = String::with_capacity(src.title.len());
    let mut depth = 0u32;
    for c in src.title.chars() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' if depth > 0 => depth -= 1,
            _ if depth == 0 => outside.push(c),
            _ => {}
        }
    }
    let mut base = outside.as_str();
    for d in DASHES {
        if let Some(i) = base.find(d) {
            base = &base[..i];
        }
    }
    // ASCII lowercasing keeps byte offsets valid for slicing the original text.
    let lower = base.to_ascii_lowercase();
    let mut cut = base.len();
    for kw in [" feat.", " feat ", " ft.", " ft ", " featuring "] {
        if let Some(i) = lower.find(kw) {
            cut = cut.min(i);
        }
    }
    let mut q: String = base[..cut].split_whitespace().collect::<Vec<_>>().join(" ");
    if q.is_empty() {
        q = src.title.split_whitespace().collect::<Vec<_>>().join(" ");
    }
    if let Some(a) = src.artists.first() {
        q.push(' ');
        q.push_str(a.trim());
    }
    q
}

/// Simplified searches tried after the first query found nothing confident: the title
/// alone (an artist spelled differently on YouTube Music then does not hide the song),
/// and the title with every listed artist. Duplicates of `primary` are left out.
pub fn fallback_queries(src: &SourceTrack, primary: &str) -> Vec<String> {
    let title_only = {
        let mut q = query_for(&SourceTrack {
            artists: vec![],
            ..src.clone()
        });
        q.truncate(q.trim_end().len());
        q
    };
    let mut out = vec![];
    let mut push = |q: String| {
        let q = q.split_whitespace().collect::<Vec<_>>().join(" ");
        if !q.is_empty() && q != primary && !out.contains(&q) {
            out.push(q);
        }
    };
    push(title_only.clone());
    if src.artists.len() > 1 {
        let names: Vec<&str> = src.artists.iter().take(3).map(|a| a.trim()).collect();
        push(format!("{title_only} {}", names.join(" ")));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use flowy_plugin_api::ArtistRef;

    fn src(title: &str, artists: &[&str], secs: u64) -> SourceTrack {
        SourceTrack {
            title: title.into(),
            artists: artists.iter().map(|a| a.to_string()).collect(),
            album: None,
            duration_ms: Some(secs * 1000),
            isrc: None,
            spotify_id: None,
        }
    }

    fn yt(title: &str, artists: &[&str], secs: u64) -> Track {
        Track {
            provider: "ytmusic".into(),
            id: "x".into(),
            title: title.into(),
            artists: artists
                .iter()
                .map(|a| ArtistRef {
                    id: None,
                    name: a.to_string(),
                })
                .collect(),
            album: None,
            duration_ms: Some(secs * 1000),
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        }
    }

    fn confident(s: &SourceTrack, c: &Track) -> bool {
        is_confident(&score(s, c))
    }

    #[test]
    fn nfd_accents_fold_like_precomposed() {
        assert_eq!(normalize("Beyonce\u{301}"), "beyonce");
        assert_eq!(normalize("Gu\u{308}lu\u{308}mse"), normalize("Gülümse"));
        assert_eq!(normalize("S\u{327}ımarık"), "simarik");
    }

    #[test]
    fn turkish_folding() {
        assert_eq!(normalize("IŞIK"), normalize("ışık"));
        assert_eq!(normalize("İstanbul"), "istanbul");
        assert_eq!(normalize("ŞIMARIK"), "simarik");
        assert_eq!(normalize("Gülümse"), "gulumse");
        assert_eq!(normalize("Çiçek Dağı"), "cicek dagi");
        assert_eq!(normalize("Öp  Öp!"), "op op");
        assert_eq!(normalize("Simon & Garfunkel"), "simon and garfunkel");
        assert_eq!(normalize("Beyoncé"), "beyonce");
        assert!(!normalize("İ").contains('\u{307}'));
    }

    #[test]
    fn split_title_parts() {
        let none: Vec<String> = vec![];
        let p = split_title("Hungry Like the Wolf - 2009 Remaster", &none);
        assert_eq!(p.main, "hungry like the wolf");
        assert!(p.subs.is_empty());
        let p = split_title("VOGUE (feat. Tame Impala & FKA Twigs)", &none);
        assert_eq!((p.main.as_str(), p.subs.len()), ("vogue", 0));
        let p = split_title("Song ft. Someone", &none);
        assert_eq!(p.main, "song");
        let p = split_title("Kuzu Kuzu [Official Video]", &none);
        assert_eq!((p.main.as_str(), p.subs.len()), ("kuzu kuzu", 0));
        let p = split_title("(Intro)", &none);
        assert_eq!(p.main, "intro");
        let p = split_title("Tarkan - Dudu (Official Video)", &["tarkan".to_string()]);
        assert_eq!((p.main.as_str(), p.subs.len()), ("dudu", 0));
        let p = split_title("Danger Zone - From \"Top Gun\" Original Soundtrack", &none);
        assert_eq!((p.main.as_str(), p.subs.len()), ("danger zone", 0));
        let p = split_title("Song (Part 2)", &none);
        assert_eq!(p.subs, vec!["part 2"]);
        let p = split_title("Dudu (Canlı)", &none);
        assert_eq!(p.subs, vec!["canli"]);
    }

    #[test]
    fn exact_and_turkish_case_match() {
        assert!(confident(
            &src("Şımarık", &["Tarkan"], 236),
            &yt("Şımarık", &["Tarkan"], 237)
        ));
        assert!(confident(
            &src("IŞIKLAR", &["Sezen Aksu"], 200),
            &yt("Işıklar", &["SEZEN AKSU"], 201)
        ));
        let s = score(
            &src("Dudu", &["Tarkan"], 274),
            &yt("Tarkan - Dudu (Official Video)", &["TarkanVEVO"], 279),
        );
        assert!(
            s.title_equal && s.artist >= 0.85 && is_confident(&s),
            "{s:?}"
        );
    }

    #[test]
    fn remaster_feat_and_subtitles_do_not_hurt() {
        assert!(confident(
            &src(
                "Here Comes The Sun - Remastered 2009",
                &["The Beatles"],
                185
            ),
            &yt("Here Comes The Sun", &["The Beatles"], 186)
        ));
        assert!(confident(
            &src(
                "VOGUE (feat. Tame Impala & FKA Twigs)",
                &["Don Toliver", "Tame Impala", "FKA twigs"],
                188
            ),
            &yt(
                "VOGUE (feat. Tame Impala ve FKA Twigs)",
                &["Don Toliver"],
                188
            )
        ));
        assert!(confident(
            &src(
                "Sweet Dreams (Are Made of This) - 2005 Remaster",
                &["Eurythmics"],
                216
            ),
            &yt("Sweet Dreams (Are Made of This)", &["Eurythmics"], 217)
        ));
        assert!(confident(
            &src(
                "Caribbean Queen (No More Love On the Run)",
                &["Billy Ocean"],
                236
            ),
            &yt("Caribbean Queen", &["Billy Ocean"], 238)
        ));
    }

    #[test]
    fn containment_alone_is_not_confident() {
        let s = score(
            &src("Yesterday", &["The Beatles"], 125),
            &yt("Yesterday's Wine", &["The Beatles"], 126),
        );
        assert!(!is_confident(&s), "{s:?}");
        assert!(!confident(
            &src("Love", &["The Beatles"], 140),
            &yt("Love Me Do", &["The Beatles"], 141)
        ));
    }

    #[test]
    fn part_numbers_are_significant() {
        let p1 = src("Another Brick in the Wall (Part 1)", &["Pink Floyd"], 190);
        assert!(!confident(
            &p1,
            &yt("Another Brick in the Wall (Part 2)", &["Pink Floyd"], 190)
        ));
        assert!(confident(
            &p1,
            &yt("Another Brick in the Wall (Part 1)", &["Pink Floyd"], 191)
        ));
        let p = src("Bohemian Rhapsody, Pt. II", &["X"], 200);
        assert!(!confident(&p, &yt("Bohemian Rhapsody, Pt. I", &["X"], 200)));
        let p = src("Song", &["X"], 200);
        assert!(!confident(&p, &yt("Song (Part 2)", &["X"], 200)));
    }

    #[test]
    fn version_markers_penalised() {
        let orig = src("Dudu", &["Tarkan"], 274);
        let good = score(&orig, &yt("Dudu", &["Tarkan"], 274));
        let remix = score(&orig, &yt("Dudu (Remix)", &["Tarkan"], 274));
        let live = score(&orig, &yt("Dudu - Live", &["Tarkan"], 274));
        assert!(good.total > remix.total && good.total > live.total);
        assert!(!is_confident(&remix) && !is_confident(&live));
        assert!(confident(
            &src("Dudu (Canlı)", &["Tarkan"], 300),
            &yt("Dudu (Canlı)", &["Tarkan"], 301)
        ));
        assert!(!confident(
            &src("Dudu", &["Tarkan"], 300),
            &yt("Dudu (Canlı)", &["Tarkan"], 301)
        ));
    }

    #[test]
    fn markers_in_artist_names_are_ignored() {
        assert!(confident(
            &src("Lightning Crashes", &["Live"], 325),
            &yt("Lightning Crashes", &["Live"], 326)
        ));
        assert!(confident(
            &src("Sky", &["Tribute"], 200),
            &yt("Sky", &["Tribute"], 200)
        ));
    }

    #[test]
    fn karaoke_and_tribute_uploads_rejected() {
        let orig = src(
            "Hungry Like the Wolf - 2009 Remaster",
            &["Duran Duran"],
            220,
        );
        for cand in [
            yt(
                "Hungry Like the Wolf (Originally Performed By Duran Duran) [Full Vocal Version]",
                &["Chart Collective"],
                220,
            ),
            yt(
                "Hungry Like the Wolf (made popular by Duran Duran)",
                &["Party Tyme"],
                220,
            ),
            yt("Hungry Like the Wolf (Re-Recorded)", &["Duran Duran"], 220),
            yt(
                "Hungry Like the Wolf",
                &["Done Again (In The Style of Duran Duran)"],
                220,
            ),
            yt(
                "Hungry Like the Wolf",
                &["Karaoke Hits", "Duran Duran"],
                220,
            ),
            yt(
                "Hungry Like the Wolf (Karaoke Version)",
                &["Duran Duran"],
                220,
            ),
        ] {
            assert!(!confident(&orig, &cand), "{}", cand.title);
        }
        assert!(confident(
            &orig,
            &yt("Hungry Like the Wolf", &["Duran Duran"], 221)
        ));
    }

    #[test]
    fn listed_artist_beats_title_mention() {
        let orig = src("Could You Be Loved", &["Bob Marley & The Wailers"], 237);
        let listed = score(
            &orig,
            &yt("Could You Be Loved", &["Bob Marley & The Wailers"], 237),
        );
        let band = score(&orig, &yt("Could You Be Loved", &["Bob Marley"], 237));
        let upload = score(
            &orig,
            &yt(
                "Bob Marley & The Wailers - Could You Be Loved",
                &["Some Uploader"],
                237,
            ),
        );
        assert!(listed.total > upload.total, "{listed:?} {upload:?}");
        assert!(is_confident(&listed) && is_confident(&band) && !is_confident(&upload));
    }

    #[test]
    fn artist_match_on_whole_words() {
        let t = |name: &str| yt("Song", &[name], 200);
        assert!(artist_score(&["Eve".into()], &t("Evergrey")) < 0.5);
        assert!(artist_score(&["Prince".into()], &t("Princess Nokia")) < 0.5);
        assert!(artist_score(&["Tarkan".into()], &t("Tarkan - Topic")) >= 0.85);
        assert!(artist_score(&["Tarkan".into()], &t("TarkanVEVO")) >= 0.85);
    }

    #[test]
    fn duration_gates() {
        assert_eq!(duration_score(Some(200_000), Some(203_000)), 1.0);
        assert_eq!(duration_score(Some(200_000), Some(209_000)), 0.6);
        assert_eq!(duration_score(None, Some(1)), 0.5);
        let o = src("Dudu", &["Tarkan"], 274);
        assert!(confident(&o, &yt("Dudu", &["Tarkan"], 281)));
        let s = score(&o, &yt("Dudu", &["Tarkan"], 283));
        assert!(!is_confident(&s) && is_plausible(&s), "{s:?}");
        let s = score(&o, &yt("Dudu", &["Tarkan"], 300));
        assert!(!is_plausible(&s), "{s:?}");
    }

    #[test]
    fn wrong_artist_not_confident() {
        assert!(!confident(
            &src("Hello", &["Adele"], 295),
            &yt("Hello", &["Lionel Richie"], 295)
        ));
        let s = score(
            &src("Gesi Bağları", &["Barış Manço"], 200),
            &yt("Bambaşka", &["Kim"], 200),
        );
        assert!(!is_plausible(&s), "{s:?}");
    }

    #[test]
    fn query_keeps_original_text() {
        assert_eq!(
            query_for(&src(
                "Hungry Like the Wolf - 2009 Remaster",
                &["Duran Duran", "X"],
                1
            )),
            "Hungry Like the Wolf Duran Duran"
        );
        assert_eq!(
            query_for(&src("Şımarık (Remix) feat. X", &["Tarkan"], 1)),
            "Şımarık Tarkan"
        );
        assert_eq!(query_for(&src("(Intro)", &["A"], 1)), "(Intro) A");
    }

    #[test]
    fn fallback_queries_are_simpler_and_distinct() {
        let s = src("Şımarık (Remastered) - feat. X", &["Tarkan", "Ceza"], 200);
        let primary = query_for(&s);
        assert_eq!(primary, "Şımarık Tarkan");
        let f = fallback_queries(&s, &primary);
        assert_eq!(f, vec!["Şımarık", "Şımarık Tarkan Ceza"]);
        // One artist: only the title-only query is added; never the primary again.
        let one = src("Dudu", &["Tarkan"], 200);
        assert_eq!(fallback_queries(&one, &query_for(&one)), vec!["Dudu"]);
        let none = src("Dudu", &[], 200);
        assert!(fallback_queries(&none, &query_for(&none)).is_empty());
    }

    #[test]
    fn same_words_in_or_out_of_brackets_are_equal_titles() {
        assert!(confident(
            &src("Eyşan Unutamıyorum", &["Toygar Işıklı"], 161),
            &yt("Eyşan (Unutamıyorum)", &["Toygar Işıklı"], 160)
        ));
        // A different bracket content is still a different song.
        assert!(!confident(
            &src("Eyşan", &["Toygar Işıklı"], 161),
            &yt("Eyşan (Remix)", &["Toygar Işıklı"], 161)
        ));
    }

    #[test]
    fn re_upload_with_artist_only_in_title_stays_uncertain() {
        // Deliberate precision choice (measured on the live sample: these are mostly
        // right but unverifiable): offered as uncertain, never silently accepted.
        let up = score(
            &src("Alnının Yazısı", &["Gülşen"], 224),
            &yt("Gülsen - Alnının Yazısı", &["9191godfather"], 223),
        );
        assert!(!is_confident(&up) && is_plausible(&up), "{up:?}");
        let other = score(
            &src("Geçti O Günler", &["POI"], 222),
            &yt("Geçti O Günler", &["Mustafa Ceceli"], 222),
        );
        assert!(!is_confident(&other), "{other:?}");
    }

    #[test]
    fn precision_guards_stay_in_place() {
        // Live / remix / sped up versions are different recordings.
        assert!(!confident(
            &src("Dudu", &["Tarkan"], 274),
            &yt("Dudu (Live)", &["Tarkan"], 274)
        ));
        assert!(!confident(
            &src("Dudu", &["Tarkan"], 274),
            &yt("Dudu (Sped Up)", &["Tarkan"], 274)
        ));
        // Right title and artist, wrong length: uncertain at best.
        assert!(!confident(
            &src("Çingenem", &["Ebru Gündeş"], 172),
            &yt("Çingenem", &["Ebru Gündeş"], 191)
        ));
        // feat. credits and dotted/dotless i are ignored.
        assert!(confident(
            &src("IŞIK", &["Sezen Aksu", "Gülşen"], 200),
            &yt("Işık (feat. Gülşen)", &["Sezen Aksu"], 201)
        ));
    }
}
