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

/// Version markers that make a recording different; a mismatch is penalised.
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
    "slowed",
    "nightcore",
    "8d",
    "reverb",
    "re recorded",
    "rerecorded",
    "originally performed",
    "made popular",
    "in the style of",
    "tribute",
];

fn markers(norm_full: &str) -> Vec<&'static str> {
    let padded = format!(" {norm_full} ");
    MARKERS
        .iter()
        .copied()
        .filter(|m| padded.contains(&format!(" {m} ")))
        .collect()
}

/// Removes bracketed parts and a trailing " - ..." suffix (e.g. "- Remastered 2011"),
/// plus any "feat./ft./featuring ..." tail.
pub fn base_title(title: &str) -> String {
    let mut s = String::with_capacity(title.len());
    let mut depth = 0i32;
    for c in title.chars() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = (depth - 1).max(0),
            _ if depth == 0 => s.push(c),
            _ => {}
        }
    }
    let mut s = s.as_str();
    for sep in [" - ", " – ", " — "] {
        if let Some(i) = s.find(sep) {
            s = &s[..i];
        }
    }
    let norm = normalize(s);
    let padded = format!(" {norm} ");
    let mut cut = padded.len();
    for kw in [" feat ", " ft ", " featuring "] {
        if let Some(i) = padded.find(kw)
            && i > 0
        {
            cut = cut.min(i);
        }
    }
    let r = padded[..cut].trim().to_string();
    if r.is_empty() { normalize(title) } else { r }
}

fn tokens(s: &str) -> Vec<&str> {
    s.split(' ').filter(|t| !t.is_empty()).collect()
}

/// Similarity of two normalised titles in `0.0..=1.0` (token Dice, with a containment
/// bonus so "artist title official video" still matches "title").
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

/// How well one source artist appears in a candidate: 1.0 as a listed artist, 0.85 as
/// a channel-style name ("tarkanvevo"), 0.7 only inside the title (video uploads).
fn artist_hit(a: &str, cand_names: &[String], cand_title: &str) -> f32 {
    let word = format!(" {a} ");
    if cand_names.iter().any(|c| c == a) {
        1.0
    } else if cand_names.iter().any(|c| {
        format!(" {c} ").contains(&word)
            || c.replace(' ', "").starts_with(&a.replace(' ', ""))
            // "Bob Marley" listed for "Bob Marley & The Wailers".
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

/// Duration agreement: ±3 s strong, ±10 s weak.
pub fn duration_score(src_ms: Option<u64>, cand_ms: Option<u64>) -> f32 {
    match (src_ms, cand_ms) {
        (Some(a), Some(b)) => {
            let d = a.abs_diff(b);
            if d <= 3_000 {
                1.0
            } else if d <= 10_000 {
                0.6
            } else if d <= 30_000 {
                0.2
            } else {
                0.0
            }
        }
        _ => 0.5,
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Score {
    pub total: f32,
    pub title: f32,
    pub artist: f32,
    pub duration: f32,
    /// Live/remix/acoustic/... markers differ between source and candidate.
    pub version_mismatch: bool,
}

pub fn score(src: &SourceTrack, cand: &Track) -> Score {
    let src_full = normalize(&src.title);
    let cand_full = normalize(&cand.title);
    let title = title_similarity(&base_title(&src.title), &base_title(&cand.title))
        .max(title_similarity(&src_full, &cand_full));
    let artist = artist_score(&src.artists, cand);
    let duration = duration_score(src.duration_ms, cand.duration_ms);
    let sm = markers(&src_full);
    // Artist names count too: "Done Again (In The Style of ...)", "Karaoke Hits".
    let cand_artists: Vec<String> = cand.artists.iter().map(|a| normalize(&a.name)).collect();
    let cm = markers(&format!("{cand_full} {}", cand_artists.join(" ")));
    let mismatched = cm.iter().filter(|m| !sm.contains(m)).count()
        + sm.iter().filter(|m| !cm.contains(m)).count();
    let penalty = 0.25 * mismatched.min(2) as f32;
    let total = (0.5 * title + 0.3 * artist + 0.2 * duration - penalty).clamp(0.0, 1.0);
    Score {
        total,
        title,
        artist,
        duration,
        version_mismatch: mismatched > 0,
    }
}

/// Thresholds for classifying the best candidate.
pub const MATCH_MIN: f32 = 0.75;
pub const UNCERTAIN_MIN: f32 = 0.45;

/// A confident match also needs a good title, the artist as a listed or channel name
/// (not only mentioned in a video title), the same version markers and
/// no large duration gap.
pub fn is_confident(s: &Score) -> bool {
    s.total >= MATCH_MIN
        && s.title >= 0.8
        && s.artist >= 0.75
        && s.duration >= 0.2
        && !s.version_mismatch
}

/// Builds the search query for a source track.
pub fn query_for(src: &SourceTrack) -> String {
    let mut q = base_title(&src.title);
    if q.is_empty() {
        q = src.title.clone();
    }
    if let Some(a) = src.artists.first() {
        q.push(' ');
        q.push_str(a);
    }
    q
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
        }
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
    fn base_title_strips_noise() {
        assert_eq!(
            base_title("Hungry Like the Wolf - 2009 Remaster"),
            "hungry like the wolf"
        );
        assert_eq!(base_title("VOGUE (feat. Tame Impala & FKA Twigs)"), "vogue");
        assert_eq!(base_title("Song ft. Someone"), "song");
        assert_eq!(
            base_title("Here Comes The Sun - Remastered 2009"),
            "here comes the sun"
        );
        assert_eq!(base_title("Kuzu Kuzu [Official Video]"), "kuzu kuzu");
        assert_eq!(base_title("(Intro)"), "intro");
    }

    #[test]
    fn exact_match_is_confident() {
        let s = score(
            &src("Şımarık", &["Tarkan"], 236),
            &yt("Şımarık", &["Tarkan"], 237),
        );
        assert!(is_confident(&s), "{s:?}");
    }

    #[test]
    fn turkish_case_variants_match() {
        let s = score(
            &src("IŞIKLAR", &["Sezen Aksu"], 200),
            &yt("Işıklar", &["SEZEN AKSU"], 201),
        );
        assert!(is_confident(&s), "{s:?}");
        let s = score(
            &src("Dudu", &["Tarkan"], 274),
            &yt("Tarkan - Dudu (Official Video)", &["TarkanVEVO"], 280),
        );
        assert!(
            s.title >= 0.85 && s.artist >= 0.85 && is_confident(&s),
            "{s:?}"
        );
    }

    #[test]
    fn remaster_and_feat_do_not_hurt() {
        let s = score(
            &src(
                "Here Comes The Sun - Remastered 2009",
                &["The Beatles"],
                185,
            ),
            &yt("Here Comes The Sun", &["The Beatles"], 186),
        );
        assert!(is_confident(&s), "{s:?}");
        let s = score(
            &src(
                "VOGUE (feat. Tame Impala & FKA Twigs)",
                &["Don Toliver", "Tame Impala", "FKA twigs"],
                188,
            ),
            &yt("VOGUE", &["Don Toliver", "Tame Impala", "FKA twigs"], 188),
        );
        assert!(is_confident(&s), "{s:?}");
    }

    #[test]
    fn version_markers_penalised() {
        let orig = src("Dudu", &["Tarkan"], 274);
        let good = score(&orig, &yt("Dudu", &["Tarkan"], 274));
        let remix = score(&orig, &yt("Dudu (Remix)", &["Tarkan"], 274));
        let live = score(&orig, &yt("Dudu - Live", &["Tarkan"], 274));
        assert!(good.total > remix.total && good.total > live.total);
        assert!(!is_confident(&remix), "{remix:?}");
        assert!(!is_confident(&live), "{live:?}");
        // A requested live version matches a live candidate.
        let s = score(
            &src("Dudu (Canlı)", &["Tarkan"], 300),
            &yt("Dudu (Canlı)", &["Tarkan"], 301),
        );
        assert!(is_confident(&s), "{s:?}");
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
                "Hungry Like the Wolf",
                &["Done Again (In The Style of Duran Duran)"],
                220,
            ),
            yt(
                "Hungry Like the Wolf (made popular by Duran Duran)",
                &["Party Tyme"],
                220,
            ),
            yt("Hungry Like the Wolf (Re-Recorded)", &["Duran Duran"], 220),
        ] {
            let s = score(&orig, &cand);
            assert!(!is_confident(&s), "{} {s:?}", cand.title);
        }
        let real = score(&orig, &yt("Hungry Like the Wolf", &["Duran Duran"], 221));
        assert!(is_confident(&real), "{real:?}");
    }

    #[test]
    fn listed_artist_beats_title_mention() {
        let orig = src("Could You Be Loved", &["Bob Marley & The Wailers"], 237);
        let listed = score(
            &orig,
            &yt("Could You Be Loved", &["Bob Marley & The Wailers"], 237),
        );
        let upload = score(
            &orig,
            &yt(
                "Bob Marley & The Wailers - Could You Be Loved",
                &["Some Uploader"],
                237,
            ),
        );
        assert!(listed.total > upload.total, "{listed:?} {upload:?}");
        assert!(is_confident(&listed) && !is_confident(&upload));
    }

    #[test]
    fn duration_tiers() {
        assert_eq!(duration_score(Some(200_000), Some(203_000)), 1.0);
        assert_eq!(duration_score(Some(200_000), Some(209_000)), 0.6);
        assert_eq!(duration_score(Some(200_000), Some(225_000)), 0.2);
        assert_eq!(duration_score(Some(200_000), Some(300_000)), 0.0);
        assert_eq!(duration_score(None, Some(1)), 0.5);
        let s = score(
            &src("Dudu", &["Tarkan"], 274),
            &yt("Dudu", &["Tarkan"], 420),
        );
        assert!(!is_confident(&s), "{s:?}");
    }

    #[test]
    fn wrong_artist_not_confident() {
        let s = score(
            &src("Hello", &["Adele"], 295),
            &yt("Hello", &["Lionel Richie"], 250),
        );
        assert!(!is_confident(&s), "{s:?}");
        let s = score(
            &src("Gesi Bağları", &["Barış Manço"], 200),
            &yt("Bambaşka", &["Kim"], 100),
        );
        assert!(s.total < UNCERTAIN_MIN, "{s:?}");
    }

    #[test]
    fn query_uses_base_title_and_primary_artist() {
        assert_eq!(
            query_for(&src(
                "Hungry Like the Wolf - 2009 Remaster",
                &["Duran Duran", "X"],
                1
            )),
            "hungry like the wolf Duran Duran"
        );
    }
}
