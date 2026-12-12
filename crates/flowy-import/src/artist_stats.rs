//! Public artist statistics. Only a unique, high-confidence MusicBrainz match is used.

use std::sync::LazyLock;

use regex::Regex;
use serde::Deserialize;
use url::Url;

use crate::error::ImportError;
use crate::http::{
    MUSICBRAINZ_HOST, Page, SPOTIFY_HOST, default_client, direct_client, get_musicbrainz,
    get_spotify_artist_page, is_allowed,
};

#[derive(Deserialize)]
struct Search {
    count: usize,
    artists: Vec<Candidate>,
}

#[derive(Deserialize)]
struct Candidate {
    id: String,
    name: String,
    score: u32,
}

#[derive(Deserialize)]
struct Lookup {
    id: String,
    name: String,
    #[serde(default)]
    relations: Vec<Relation>,
}

#[derive(Deserialize)]
struct Recordings {
    #[serde(default)]
    recordings: Vec<Recording>,
}

#[derive(Deserialize)]
struct Recording {
    title: String,
}

#[derive(Deserialize)]
struct Relation {
    #[serde(rename = "type")]
    kind: String,
    url: Option<Resource>,
}

#[derive(Deserialize)]
struct Resource {
    resource: String,
}

fn normalized(name: &str) -> String {
    name.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace('İ', "i")
        .to_lowercase()
}

/// Track titles compare case-insensitively with the Turkish dotless i folded.
fn title_key(title: &str) -> String {
    normalized(title).replace('ı', "i")
}

fn mbid(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(at, c)| match at {
            8 | 13 | 18 | 23 => c == b'-',
            _ => c.is_ascii_hexdigit(),
        })
}

fn unique_mbid<'a>(search: &'a Search, name: &str) -> Option<(&'a str, u32)> {
    if name.is_empty() || search.count > search.artists.len() {
        return None;
    }
    let mut exact = search
        .artists
        .iter()
        .filter(|a| normalized(&a.name) == name);
    let candidate = exact.next()?;
    (candidate.score >= 95 && exact.next().is_none() && mbid(&candidate.id))
        .then_some((candidate.id.as_str(), candidate.score))
}

fn spotify_id(link: &str) -> Option<String> {
    let url = Url::parse(link).ok()?;
    if !is_allowed(&url) {
        return None;
    }
    let id = url.path().strip_prefix("/artist/")?;
    (id.len() == 22 && id.bytes().all(|c| c.is_ascii_alphanumeric())).then(|| id.to_owned())
}

fn unique_spotify_id(lookup: &Lookup, mbid: &str, name: &str) -> Option<String> {
    if lookup.id != mbid || normalized(&lookup.name) != name {
        return None;
    }
    let mut ids = lookup
        .relations
        .iter()
        .filter(|r| r.kind == "free streaming")
        .filter_map(|r| spotify_id(&r.url.as_ref()?.resource));
    let first = ids.next()?;
    ids.all(|id| id == first).then_some(first)
}

/// Whether the MusicBrainz artist is tied to the YouTube channel being viewed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Link {
    /// A YouTube channel link names this very channel.
    Verified,
    /// A YouTube channel link names another channel: a different artist.
    Rejected,
    /// No usable YouTube channel link.
    Unverified,
}

fn youtube_channel(link: &str) -> Option<String> {
    let url = Url::parse(link).ok()?;
    if url.scheme() != "https" {
        return None;
    }
    let host = url.host_str()?;
    if !matches!(
        host,
        "youtube.com" | "www.youtube.com" | "m.youtube.com" | "music.youtube.com"
    ) {
        return None;
    }
    let id = url.path().strip_prefix("/channel/")?.trim_end_matches('/');
    (id.len() == 24
        && id.starts_with("UC")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
    .then(|| id.to_owned())
}

fn youtube_link(lookup: &Lookup, channel: &str) -> Link {
    let mut seen = false;
    for rel in &lookup.relations {
        let Some(found) = rel.url.as_ref().and_then(|u| youtube_channel(&u.resource)) else {
            continue;
        };
        if found == channel {
            return Link::Verified;
        }
        seen = true;
    }
    if seen {
        Link::Rejected
    } else {
        Link::Unverified
    }
}

/// `Some(verdict)` when decided without more evidence; `None` when the strict name match
/// (score 100) still needs a corroboration (shared track titles).
fn decide(link: Link, score: u32) -> Option<bool> {
    match link {
        Link::Verified => Some(true),
        Link::Rejected => Some(false),
        Link::Unverified if score < 100 => Some(false),
        Link::Unverified => None,
    }
}

/// Distinct (normalized) titles shared between the YouTube top tracks and the MusicBrainz
/// recordings; one is enough only when YouTube lists a single track.
fn corroborated(top_tracks: &[String], recordings: &Recordings) -> bool {
    let mine: std::collections::HashSet<String> = top_tracks
        .iter()
        .map(|t| title_key(t))
        .filter(|t| t.chars().count() >= 3)
        .collect();
    let shared = recordings
        .recordings
        .iter()
        .map(|r| title_key(&r.title))
        .filter(|t| mine.contains(t))
        .collect::<std::collections::HashSet<_>>()
        .len();
    shared >= mine.len().clamp(1, 2)
}

fn search_url(name: &str) -> Url {
    // The artist name is a quoted Lucene term, then URL-encoded by Url.
    let term = name.replace('\\', "\\\\").replace('"', "\\\"");
    let mut url = Url::parse(&format!("https://{MUSICBRAINZ_HOST}/ws/2/artist")).unwrap();
    url.query_pairs_mut()
        .append_pair("query", &format!("artist:\"{term}\""))
        .append_pair("fmt", "json")
        .append_pair("limit", "100");
    url
}

async fn read_musicbrainz<T: serde::de::DeserializeOwned>(
    client: &reqwest::Client,
    url: Url,
) -> Result<Option<T>, ImportError> {
    match get_musicbrainz(client, url).await? {
        Page::Body(body) => serde_json::from_str(&body)
            .map(Some)
            .map_err(|_| ImportError::Parse("MusicBrainz yanıtı okunamadı".into())),
        Page::NotFound => Ok(None),
        Page::RateLimited(_) => Err(ImportError::Network("MusicBrainz istek sınırı".into())),
    }
}

/// MusicBrainz is skipped for a while after it failed (it answers 503 when rate limited).
static COOLDOWN: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
const COOLDOWN_FOR: std::time::Duration = std::time::Duration::from_secs(300);

/// An anonymous lookup for the YouTube artist `channel_id` named `name`, whose top tracks
/// are `top_tracks`. A successful lookup without a trustworthy count is cacheable;
/// transient HTTP and decoding errors are returned to the caller.
pub async fn spotify_monthly_listeners(
    name: &str,
    channel_id: &str,
    top_tracks: &[String],
) -> Result<Option<u64>, ImportError> {
    if name.trim().is_empty() || name.len() > 512 {
        return Ok(None);
    }
    if COOLDOWN
        .lock()
        .ok()
        .and_then(|c| *c)
        .is_some_and(|at| at.elapsed() < COOLDOWN_FOR)
    {
        return Err(ImportError::Network("MusicBrainz bekleniyor".into()));
    }
    let result = lookup_spotify(name, channel_id, top_tracks).await;
    if matches!(result, Err(ImportError::Network(_)))
        && let Ok(mut c) = COOLDOWN.lock()
    {
        *c = Some(std::time::Instant::now());
    }
    result
}

async fn lookup_spotify(
    name: &str,
    channel_id: &str,
    top_tracks: &[String],
) -> Result<Option<u64>, ImportError> {
    let normalized_name = normalized(name);
    let client =
        direct_client().map_err(|_| ImportError::Network("HTTP istemcisi açılamadı".into()))?;
    let Some(search) = read_musicbrainz::<Search>(&client, search_url(name)).await? else {
        return Ok(None);
    };
    let Some((mbid, score)) = unique_mbid(&search, &normalized_name) else {
        return Ok(None);
    };
    let url = Url::parse(&format!(
        "https://{MUSICBRAINZ_HOST}/ws/2/artist/{mbid}?inc=url-rels&fmt=json"
    ))
    .unwrap();
    let Some(lookup) = read_musicbrainz::<Lookup>(&client, url).await? else {
        return Ok(None);
    };
    let link = youtube_link(&lookup, channel_id);
    let Some(spotify_id) = unique_spotify_id(&lookup, mbid, &normalized_name) else {
        return Ok(None);
    };
    let trusted = match decide(link, score) {
        Some(v) => v,
        None => {
            let url = Url::parse(&format!(
                "https://{MUSICBRAINZ_HOST}/ws/2/recording?artist={mbid}&fmt=json&limit=100"
            ))
            .unwrap();
            match read_musicbrainz::<Recordings>(&client, url).await? {
                Some(r) => corroborated(top_tracks, &r),
                None => false,
            }
        }
    };
    if !trusted {
        return Ok(None);
    }
    let spotify =
        default_client().map_err(|_| ImportError::Network("HTTP istemcisi açılamadı".into()))?;
    let Some(html) = get_spotify_artist_page(
        &spotify,
        &format!("https://{SPOTIFY_HOST}/artist/{spotify_id}"),
    )
    .await?
    else {
        return Ok(None);
    };
    // The HTML scan can take a while on a large page: keep it off the async threads.
    Ok(
        tokio::task::spawn_blocking(move || parse_monthly_listeners(&html))
            .await
            .unwrap_or(None),
    )
}

// Tokenize the tags relevant to metadata. Consume quoted attributes, comments
// and raw script/style text before examining the next tag.
static TAGS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r#"(?is)<!--.*?(?:-->|$)|<(script|style)(?:\s[^>]*|)>.*?(?:</(?:script|style)\s*>|$)|</?(head|body)\b[^>]*>|<meta(\s+(?:[^>"']|"[^"]*"|'[^']*')*)>|<[^>"']*(?:"[^"]*"|'[^']*'|[^>"'])*>"#
).unwrap()
});
static ATTR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)([^\s=<>"'/]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'=<>]+)))?"#).unwrap()
});
static STAT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?i)^([0-9][0-9., '\u{2019}\s]*?)\s*(k|mio\.?|mn|m|b|bin|mil|millones|milyon|mrd\.?)?\s+(monthly listeners?|aylık dinleyici(?:ler)?|auditeurs? mensuels?|monatliche hörer(?:\s*innen|innen)?|oyentes mensuales|ouvintes mensais|ascoltatori mensili)(?:[.!]|\s|$)"
).unwrap()
});

fn parse_monthly_listeners(html: &str) -> Option<u64> {
    let mut count = None;
    for tag in TAGS.captures_iter(html) {
        if tag
            .get(2)
            .is_some_and(|m| m.as_str().eq_ignore_ascii_case("body") || tag[0].starts_with("</"))
        {
            break;
        }
        let Some(attrs) = tag.get(3) else { continue };
        let mut description = false;
        let mut content = None;
        for attr in ATTR.captures_iter(attrs.as_str()) {
            let Some(value) = (2..=4).find_map(|i| attr.get(i).map(|m| m.as_str())) else {
                continue;
            };
            let key = &attr[1];
            description |= (key.eq_ignore_ascii_case("name")
                || key.eq_ignore_ascii_case("property"))
                && (value.eq_ignore_ascii_case("og:description")
                    || value.eq_ignore_ascii_case("description"));
            if key.eq_ignore_ascii_case("content") {
                content = Some(value);
            }
        }
        let Some(value) = content.filter(|_| description).and_then(description_count) else {
            continue;
        };
        if count.is_some_and(|previous| previous != value) {
            return None;
        }
        count = Some(value);
    }
    count
}

fn description_count(content: &str) -> Option<u64> {
    let decoded = content
        .replace("&middot;", "·")
        .replace("&#183;", "·")
        .replace("&#xB7;", "·")
        .replace("&nbsp;", " ")
        .replace("&thinsp;", " ")
        .replace("&#160;", " ")
        .replace("&#8239;", " ");
    // Spotify places the count after the artist name and a middle dot.
    let text = decoded
        .split_once('·')
        .map_or(decoded.as_str(), |(_, tail)| tail)
        .trim();
    let stat = STAT.captures(text)?;
    let number = stat[1].trim();
    let unit = stat.get(2).map(|m| m.as_str().to_lowercase());
    match unit.as_deref() {
        Some("m" | "mn" | "mio" | "mio." | "milyon" | "millones") => {
            compact_count(number, 1_000_000)
        }
        Some("k" | "bin" | "mil") => compact_count(number, 1_000),
        Some("b" | "mrd" | "mrd.") => compact_count(number, 1_000_000_000),
        Some(_) => None,
        None => grouped_count(number),
    }
}

fn digits(s: &str) -> Option<u64> {
    (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        .then(|| s.parse().ok())
        .flatten()
}

fn compact_count(number: &str, scale: u64) -> Option<u64> {
    let Some((whole, fraction)) = number.split_once(['.', ',']) else {
        return digits(number)?.checked_mul(scale);
    };
    // Three digits after a separator in a compact form can also be grouping.
    if fraction.len() > 2 || whole.len() > 3 {
        return None;
    }
    let extra = digits(fraction)?.checked_mul(scale / 10_u64.pow(fraction.len() as u32))?;
    digits(whole)?.checked_mul(scale)?.checked_add(extra)
}

fn grouped_count(number: &str) -> Option<u64> {
    let sep = number.chars().find(|c| !c.is_ascii_digit());
    let Some(sep) = sep else {
        return digits(number);
    };
    let mut groups = number.split(sep);
    let first = groups.next()?;
    if first.len() > 3 {
        return None;
    }
    let mut value = digits(first)?;
    for group in groups {
        if group.len() != 3 {
            return None;
        }
        value = value.checked_mul(1_000)?.checked_add(digits(group)?)?;
    }
    Some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "01234567-89ab-4def-8123-0123456789ab";
    const OTHER: &str = "11234567-89ab-4def-8123-0123456789ab";
    const SPOTIFY: &str = "ABCDE12345abcde67890AB";

    #[test]
    fn parses_localized_server_metadata() {
        for (html, number) in [
            (
                r#"<meta property="og:description" content="Örnek · 1.2M monthly listeners.">"#,
                1_200_000,
            ),
            (
                "<META content='Örnek &middot; 1,25 Mn aylık dinleyici.' name='description'>",
                1_250_000,
            ),
            (
                "<meta name=description content='Örnek · 845,123 monthly listeners.'/>",
                845_123,
            ),
            (
                "<meta name=description content='Örnek · 845.123 monatliche Hörer.'>",
                845_123,
            ),
            (
                "<meta name=description content='Örnek · 845&#8239;123 auditeurs mensuels.'>",
                845_123,
            ),
            (
                "<meta name=description content='Örnek · 845 bin aylık dinleyici'>",
                845_000,
            ),
            (
                "<meta name=description content='Örnek · 1,2 millones oyentes mensuales.'>",
                1_200_000,
            ),
            (
                "<meta name=description content='Örnek · 0 monthly listeners.'>",
                0,
            ),
        ] {
            assert_eq!(parse_monthly_listeners(html), Some(number), "{html}");
        }
    }

    #[test]
    fn rejects_non_metadata_ambiguous_and_broken_counts() {
        for html in [
            "<!-- <meta name=description content='A · 1M monthly listeners.'> -->",
            "<script>let x = \"<meta name=description content='A · 1M monthly listeners.'>\";</script>",
            "<body><meta name=description content='A · 1M monthly listeners.'>",
            "<meta name=other content='A · 1M monthly listeners.'>",
            "<meta name=description content='A · 1M followers.'>",
            "<meta name=description content='A · 12,34 monthly listeners.'>",
            "<meta name=description content='A · 1,234M monthly listeners.'>",
            "<meta name=description content='A · 1M monthly listeners.'><meta property=og:description content='A · 2M monthly listeners.'>",
        ] {
            assert_eq!(parse_monthly_listeners(html), None, "{html}");
        }
    }

    fn candidate(id: &str, name: &str, score: u32) -> Candidate {
        Candidate {
            id: id.into(),
            name: name.into(),
            score,
        }
    }

    #[test]
    fn musicbrainz_requires_exact_name_score_and_uniqueness() {
        let name = normalized("  ÖRNEK  Grup ");
        let mut search = Search {
            count: 2,
            artists: vec![
                candidate(OTHER, "Ornek Grup", 100),
                candidate(ID, "Örnek Grup", 95),
            ],
        };
        assert_eq!(unique_mbid(&search, &name), Some((ID, 95)));
        search.artists[1].score = 94;
        assert_eq!(unique_mbid(&search, &name), None);
        search.artists[1].score = 100;
        search.artists[0].name = "Örnek Grup".into();
        assert_eq!(unique_mbid(&search, &name), None);
        search.artists[0].name = "Örnek-Grup".into();
        assert_eq!(unique_mbid(&search, &name), Some((ID, 100)));
        search.count = 3;
        assert_eq!(unique_mbid(&search, &name), None);
    }

    #[test]
    fn musicbrainz_uses_only_unique_canonical_free_streaming_links() {
        let good = format!("https://open.spotify.com/artist/{SPOTIFY}");
        assert_eq!(spotify_id(&good).as_deref(), Some(SPOTIFY));
        for bad in [
            format!("https://open.spotify.com.evil.test/artist/{SPOTIFY}"),
            format!("https://open.spotify.com/track/{SPOTIFY}"),
            format!("https://open.spotify.com/artist/{SPOTIFY}/extra"),
            format!("http://open.spotify.com/artist/{SPOTIFY}"),
        ] {
            assert_eq!(spotify_id(&bad), None);
        }
        let lookup = |kind: &str, extra: Option<&str>| Lookup {
            id: ID.into(),
            name: "Örnek".into(),
            relations: std::iter::once(good.as_str())
                .chain(extra)
                .map(|link| Relation {
                    kind: kind.into(),
                    url: Some(Resource {
                        resource: link.into(),
                    }),
                })
                .collect(),
        };
        assert_eq!(
            unique_spotify_id(&lookup("free streaming", None), ID, "örnek").as_deref(),
            Some(SPOTIFY)
        );
        assert_eq!(
            unique_spotify_id(&lookup("streaming", None), ID, "örnek"),
            None
        );
        assert_eq!(
            unique_spotify_id(
                &lookup(
                    "free streaming",
                    Some("https://open.spotify.com/artist/ABCDE12345abcde67890AC")
                ),
                ID,
                "örnek"
            ),
            None
        );
    }

    const CHANNEL: &str = "UCabcdefghijklmnopqrstuv";

    fn with_links(links: &[&str]) -> Lookup {
        Lookup {
            id: ID.into(),
            name: "Örnek".into(),
            relations: links
                .iter()
                .map(|l| Relation {
                    kind: "youtube".into(),
                    url: Some(Resource {
                        resource: (*l).into(),
                    }),
                })
                .collect(),
        }
    }

    #[test]
    fn youtube_channel_link_must_match_the_viewed_channel() {
        let own = format!("https://www.youtube.com/channel/{CHANNEL}");
        let music = format!("https://music.youtube.com/channel/{CHANNEL}");
        let other = "https://www.youtube.com/channel/UCzzzzzzzzzzzzzzzzzzzzzz";
        assert_eq!(youtube_link(&with_links(&[&own]), CHANNEL), Link::Verified);
        assert_eq!(
            youtube_link(&with_links(&[&music]), CHANNEL),
            Link::Verified
        );
        assert_eq!(
            youtube_link(&with_links(&[other, &own]), CHANNEL),
            Link::Verified
        );
        assert_eq!(youtube_link(&with_links(&[other]), CHANNEL), Link::Rejected);
        // No verifiable channel link (none, a handle, a look-alike host).
        for none in [
            vec![],
            vec!["https://www.youtube.com/@ornek"],
            vec!["https://youtube.com.evil.test/channel/UCabcdefghijklmnopqrstuv"],
            vec!["http://www.youtube.com/channel/UCabcdefghijklmnopqrstuv"],
        ] {
            assert_eq!(
                youtube_link(&with_links(&none), CHANNEL),
                Link::Unverified,
                "{none:?}"
            );
        }
    }

    #[test]
    fn decision_paths_verified_rejected_and_unverified() {
        // Verified link: accepted at any accepted score. Mismatching link: never.
        assert_eq!(decide(Link::Verified, 95), Some(true));
        assert_eq!(decide(Link::Rejected, 100), Some(false));
        // No link: only a perfect score can go on, and then needs corroboration.
        assert_eq!(decide(Link::Unverified, 99), Some(false));
        assert_eq!(decide(Link::Unverified, 100), None);
        let rec = |titles: &[&str]| Recordings {
            recordings: titles
                .iter()
                .map(|t| Recording { title: (*t).into() })
                .collect(),
        };
        let top: Vec<String> = ["Gece Yolu", "Kırık Aynalar", "Son Durak"]
            .iter()
            .map(|t| (*t).into())
            .collect();
        assert!(corroborated(
            &top,
            &rec(&["gece yolu", "KIRIK AYNALAR", "Başka"])
        ));
        assert!(
            !corroborated(&top, &rec(&["Gece Yolu", "Başka"])),
            "one common title is not enough"
        );
        assert!(!corroborated(&top, &rec(&[])));
        let single = vec!["Gece Yolu".to_string()];
        assert!(corroborated(&single, &rec(&["Gece Yolu"])));
        assert!(!corroborated(&[], &rec(&["Gece Yolu"])));
    }
}
