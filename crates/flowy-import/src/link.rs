//! Strict parsing of pasted playlist/album links.

use url::Url;

use crate::error::ImportError;

/// What a pasted link points to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportLink {
    SpotifyPlaylist(String),
    SpotifyAlbum(String),
    YouTubePlaylist(String),
    /// Many Spotify track links pasted at once (Spotify: select all tracks → copy).
    /// Ids are unique, in paste order, at most [`MAX_TRACK_LINKS`].
    SpotifyTracks(Vec<String>),
}

/// Most pasted track links read; the rest are ignored (and reported).
pub const MAX_TRACK_LINKS: usize = 5000;
/// Longest pasted text scanned for track links (bytes).
pub const MAX_TRACK_TEXT: usize = 2 * 1024 * 1024;

/// Pasted text read as a list of Spotify track links.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TrackLinks {
    /// Unique track ids in paste order (at most [`MAX_TRACK_LINKS`]).
    pub ids: Vec<String>,
    /// Repeated links dropped.
    pub duplicates: usize,
    /// Pieces that were not Spotify track links (ignored).
    pub ignored: usize,
    /// More than [`MAX_TRACK_LINKS`] unique links were pasted.
    pub capped: bool,
    /// The text was longer than [`MAX_TRACK_TEXT`]; only its start was read.
    pub text_truncated: bool,
}

/// Reads one Spotify track id from a token: `https://open.spotify.com/track/<id>`
/// (optionally `intl-xx/`, query string, no scheme) or `spotify:track:<id>`.
pub fn track_id(token: &str) -> Option<&str> {
    spotify_item_id(token, "track", "spotify:track:")
}

/// Reads an episode ID using the same strict URI/URL rules as a track.
pub fn episode_id(token: &str) -> Option<&str> {
    spotify_item_id(token, "episode", "spotify:episode:")
}

fn spotify_item_id<'a>(token: &'a str, kind: &str, uri_prefix: &str) -> Option<&'a str> {
    let t = token.trim();
    if let Some(rest) = t
        .get(..uri_prefix.len())
        .filter(|p| p.eq_ignore_ascii_case(uri_prefix))
        .map(|_| &t[uri_prefix.len()..])
    {
        return is_spotify_id(rest).then_some(rest);
    }
    let lower = t.to_ascii_lowercase();
    let rest = ["https://", "http://", ""].iter().find_map(|scheme| {
        let pre = format!("{scheme}open.spotify.com/");
        lower.starts_with(&pre).then(|| &t[pre.len()..])
    })?;
    let path = rest.split(['?', '#']).next().unwrap_or_default();
    let mut segs = path.split('/').filter(|s| !s.is_empty());
    let mut first = segs.next()?;
    if is_intl_segment(&first.to_ascii_lowercase()) {
        first = segs.next()?;
    }
    if first != kind {
        return None;
    }
    let id = segs.next()?;
    (segs.next().is_none() && is_spotify_id(id)).then_some(id)
}

pub fn spotify_link_tokens(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| c.is_whitespace() || c == ',' || c == ';')
        .filter(|t| !t.is_empty())
}

/// Splits pasted text (newlines, CRLF, spaces, commas) into Spotify track links. `None`
/// when no track link is found.
pub fn parse_track_links(text: &str) -> Option<TrackLinks> {
    let text_truncated = text.len() > MAX_TRACK_TEXT;
    let mut capped = false;
    let text = if text_truncated {
        let mut end = MAX_TRACK_TEXT;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        &text[..end]
    } else {
        text
    };
    let mut out = TrackLinks::default();
    let mut seen = std::collections::HashSet::new();
    for tok in spotify_link_tokens(text) {
        match track_id(tok) {
            Some(id) if seen.contains(id) => out.duplicates += 1,
            Some(id) => {
                if out.ids.len() >= MAX_TRACK_LINKS {
                    capped = true;
                    continue;
                }
                seen.insert(id.to_string());
                out.ids.push(id.to_string());
            }
            None => out.ignored += 1,
        }
    }
    out.capped = capped;
    out.text_truncated = text_truncated;
    (!out.ids.is_empty()).then_some(out)
}

/// A pasted playlist/album link ([`parse_link`]) or, failing that, a list of Spotify
/// track links. On failure the playlist-link error is returned.
pub fn parse_input(text: &str) -> Result<ImportLink, ImportError> {
    match parse_link(text) {
        Ok(l) => Ok(l),
        Err(e) => match parse_track_links(text) {
            Some(t) => Ok(ImportLink::SpotifyTracks(t.ids)),
            None => Err(e),
        },
    }
}

const MAX_INPUT_CHARS: usize = 2048;

/// Shown for Spotify short links, which would need another host to resolve.
pub const SHORT_LINK_MESSAGE: &str =
    "Kısa bağlantı yerine tam open.spotify.com bağlantısını yapıştır";

fn invalid() -> ImportError {
    ImportError::InvalidUrl(
        "desteklenmeyen bağlantı: Spotify çalma listesi/albüm ya da YouTube (Music) çalma listesi bağlantısı yapıştırın".into(),
    )
}

/// Spotify ids are 22 base62 characters.
pub fn is_spotify_id(id: &str) -> bool {
    id.len() == 22 && id.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// YouTube playlist ids: URL-safe base64 alphabet, bounded length.
pub fn is_youtube_list_id(id: &str) -> bool {
    (10..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Parses a pasted link. Accepts `https://`, `http://` or no scheme for web links and
/// `spotify:` URIs. Everything else is rejected with a Turkish message.
pub fn parse_link(input: &str) -> Result<ImportLink, ImportError> {
    let s = input.trim();
    if s.is_empty() {
        return Err(ImportError::InvalidUrl("bağlantı boş".into()));
    }
    if s.chars().count() > MAX_INPUT_CHARS || s.chars().any(char::is_whitespace) {
        return Err(invalid());
    }
    let lower = s.to_ascii_lowercase();
    if lower.starts_with("spotify:") {
        // ASCII lowercasing keeps byte offsets, so slicing `s` is safe.
        return parse_spotify_uri(&s["spotify:".len()..]);
    }
    let with_scheme = if lower.starts_with("https://") || lower.starts_with("http://") {
        s.to_string()
    } else if s.contains("://") {
        return Err(invalid());
    } else {
        format!("https://{s}")
    };
    let url = Url::parse(&with_scheme).map_err(|_| invalid())?;
    if !url.username().is_empty() || url.password().is_some() || url.port().is_some() {
        return Err(invalid());
    }
    let host = url.host_str().ok_or_else(invalid)?.to_ascii_lowercase();
    match host.as_str() {
        "open.spotify.com" => parse_spotify_web(&url),
        "youtube.com" | "www.youtube.com" | "m.youtube.com" | "music.youtube.com" => {
            parse_youtube(&url, false)
        }
        "youtu.be" => parse_youtube(&url, true),
        // Resolving these would contact another host; ask for the full link instead.
        "spotify.link" | "spotify.app.link" | "spoti.fi" => {
            Err(ImportError::Unsupported(SHORT_LINK_MESSAGE.into()))
        }
        _ => Err(invalid()),
    }
}

fn spotify(kind: &str, id: &str) -> Result<ImportLink, ImportError> {
    if !is_spotify_id(id) {
        return Err(ImportError::InvalidUrl(
            "Spotify bağlantısındaki kimlik geçersiz".into(),
        ));
    }
    match kind {
        "playlist" => Ok(ImportLink::SpotifyPlaylist(id.to_string())),
        "album" => Ok(ImportLink::SpotifyAlbum(id.to_string())),
        "track" | "artist" | "show" | "episode" | "user" | "collection" => {
            Err(ImportError::Unsupported(
                "yalnız Spotify çalma listesi ve albüm bağlantıları aktarılabilir".into(),
            ))
        }
        _ => Err(invalid()),
    }
}

fn parse_spotify_uri(rest: &str) -> Result<ImportLink, ImportError> {
    let parts: Vec<&str> = rest.split(':').collect();
    match parts.as_slice() {
        [kind, id] => spotify(&kind.to_ascii_lowercase(), id),
        // Legacy form: spotify:user:<name>:playlist:<id>
        ["user", user, "playlist", id] if !user.is_empty() => spotify("playlist", id),
        _ => Err(invalid()),
    }
}

fn is_intl_segment(seg: &str) -> bool {
    let Some(loc) = seg.strip_prefix("intl-") else {
        return false;
    };
    let parts: Vec<&str> = loc.split('-').collect();
    matches!(parts.len(), 1 | 2)
        && parts
            .iter()
            .all(|p| (2..=4).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_alphabetic()))
}

fn parse_spotify_web(url: &Url) -> Result<ImportLink, ImportError> {
    let mut segs: Vec<&str> = url
        .path_segments()
        .map(|s| s.filter(|p| !p.is_empty()).collect())
        .unwrap_or_default();
    if segs.first().is_some_and(|s| is_intl_segment(s)) {
        segs.remove(0);
    }
    if segs.first() == Some(&"embed") {
        segs.remove(0);
    }
    match segs.as_slice() {
        [kind, id] => spotify(kind, id),
        // Legacy form: /user/<name>/playlist/<id>
        ["user", user, "playlist", id] if !user.is_empty() => spotify("playlist", id),
        _ => Err(invalid()),
    }
}

fn parse_youtube(url: &Url, short: bool) -> Result<ImportLink, ImportError> {
    let path = url.path().trim_end_matches('/');
    let path_ok = if short {
        // youtu.be/<videoId>?list=...
        let vid = path.trim_start_matches('/');
        !vid.is_empty()
            && !vid.contains('/')
            && vid
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    } else {
        matches!(path, "/playlist" | "/watch")
    };
    if !path_ok {
        return Err(invalid());
    }
    let lists: Vec<String> = url
        .query_pairs()
        .filter(|(k, _)| k == "list")
        .map(|(_, v)| v.into_owned())
        .collect();
    let [list] = lists.as_slice() else {
        return Err(ImportError::InvalidUrl(
            "bağlantıda çalma listesi (list=) bulunamadı".into(),
        ));
    };
    if !is_youtube_list_id(list) {
        if matches!(list.as_str(), "LL" | "WL" | "LM") {
            return Err(login_only());
        }
        return Err(ImportError::InvalidUrl(
            "YouTube çalma listesi kimliği geçersiz".into(),
        ));
    }
    // RDCLAK… are public YouTube Music editorial playlists; other RD… lists are mixes.
    if list.starts_with("RD") && !list.starts_with("RDCLAK") {
        return Err(ImportError::Unsupported(
            "otomatik karışımlar (Mix/radyo) aktarılamaz; kaydedilmiş bir çalma listesi bağlantısı kullanın"
                .into(),
        ));
    }
    if list.starts_with("LL") || list.starts_with("WL") || list == "LM" {
        return Err(login_only());
    }
    Ok(ImportLink::YouTubePlaylist(list.clone()))
}

fn login_only() -> ImportError {
    ImportError::Unsupported(
        "bu liste hesaba özel (Beğenilenler / Daha sonra izle); herkese açık bir liste bağlantısı kullanın"
            .into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const SP: &str = "37i9dQZF1DXcBWIGoYBM5M";
    const AL: &str = "4aawyAB9vmqN3uQ7FjRGTy";
    const YT: &str = "PLFgquLnL59alCl_2TQvOiD5Vgm1hCaGSI";

    const T1: &str = "4uLU6hMCjMI75M1A2tKUQC";
    const T2: &str = "7GhIk7Il098yCjg4BQjzvb";

    #[test]
    fn track_links_from_a_spotify_copy() {
        // Spotify desktop copy: one link per line, CRLF on Windows, `?si=` sometimes.
        let text = format!(
            "https://open.spotify.com/track/{T1}\r\nhttps://open.spotify.com/intl-tr/track/{T2}?si=abc\r\n\r\n"
        );
        let t = parse_track_links(&text).unwrap();
        assert_eq!(t.ids, vec![T1, T2]);
        assert_eq!((t.duplicates, t.ignored, t.capped), (0, 0, false));
        assert_eq!(
            parse_input(&text).unwrap(),
            ImportLink::SpotifyTracks(vec![T1.into(), T2.into()])
        );
    }

    #[test]
    fn track_links_uris_duplicates_and_junk() {
        let text = format!(
            "spotify:track:{T2}\nSPOTIFY:TRACK:{T1}\nnot a link\nhttps://open.spotify.com/track/{T2}\n\
             https://open.spotify.com/album/{AL}\nhttps://evil.example/track/{T1}\n\
             open.spotify.com/track/{T1}x\nhttps://open.spotify.com/track/{T1}/extra"
        );
        let t = parse_track_links(&text).unwrap();
        assert_eq!(t.ids, vec![T2, T1]);
        assert_eq!(t.duplicates, 1);
        assert_eq!(t.ignored, 7);
        // Slint's single-line field turns newlines into spaces.
        let one_line =
            format!("https://open.spotify.com/track/{T1} https://open.spotify.com/track/{T2}");
        assert_eq!(parse_track_links(&one_line).unwrap().ids.len(), 2);
        assert!(parse_track_links("merhaba dünya").is_none());
        assert!(parse_track_links("").is_none());
        // A playlist link stays a playlist link.
        assert_eq!(
            parse_input(&format!("https://open.spotify.com/playlist/{SP}")).unwrap(),
            ImportLink::SpotifyPlaylist(SP.into())
        );
        assert!(parse_input("merhaba").is_err());
    }

    #[test]
    fn track_links_are_capped() {
        let ids: Vec<String> = (0..MAX_TRACK_LINKS + 3)
            .map(|i| format!("{i:0>22}"))
            .collect();
        let text = ids
            .iter()
            .map(|i| format!("spotify:track:{i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let t = parse_track_links(&text).unwrap();
        assert_eq!(t.ids.len(), MAX_TRACK_LINKS);
        assert!(t.capped && !t.text_truncated);
        // A huge text: only its start is scanned, reported separately.
        let big = format!("spotify:track:{T1} {}", "x".repeat(MAX_TRACK_TEXT));
        let t = parse_track_links(&big).unwrap();
        assert_eq!(t.ids, vec![T1]);
        assert!(t.text_truncated && !t.capped);
    }

    #[test]
    fn accepted_links() {
        let pl = ImportLink::SpotifyPlaylist(SP.into());
        let al = ImportLink::SpotifyAlbum(AL.into());
        let yt = ImportLink::YouTubePlaylist(YT.into());
        let cases: Vec<(String, ImportLink)> = vec![
            (
                format!("https://open.spotify.com/playlist/{SP}"),
                pl.clone(),
            ),
            (
                format!("https://open.spotify.com/playlist/{SP}?si=abc123&pt=x"),
                pl.clone(),
            ),
            (
                format!("https://open.spotify.com/intl-tr/playlist/{SP}"),
                pl.clone(),
            ),
            (
                format!("https://open.spotify.com/intl-pt-BR/playlist/{SP}/"),
                pl.clone(),
            ),
            (format!("open.spotify.com/playlist/{SP}"), pl.clone()),
            (format!("http://open.spotify.com/playlist/{SP}"), pl.clone()),
            (
                format!("https://OPEN.SPOTIFY.COM/playlist/{SP}"),
                pl.clone(),
            ),
            (
                format!("https://open.spotify.com/embed/playlist/{SP}"),
                pl.clone(),
            ),
            (
                format!("https://open.spotify.com/user/spotify/playlist/{SP}"),
                pl.clone(),
            ),
            (format!("  spotify:playlist:{SP}  "), pl.clone()),
            (format!("spotify:user:spotify:playlist:{SP}"), pl.clone()),
            (
                format!("https://open.spotify.com/album/{AL}?si=x"),
                al.clone(),
            ),
            (
                format!("https://open.spotify.com/intl-de/album/{AL}"),
                al.clone(),
            ),
            (format!("spotify:album:{AL}"), al.clone()),
            (
                format!("https://www.youtube.com/playlist?list={YT}"),
                yt.clone(),
            ),
            (
                format!("https://youtube.com/playlist?list={YT}&si=abc"),
                yt.clone(),
            ),
            (
                format!("https://m.youtube.com/playlist?list={YT}"),
                yt.clone(),
            ),
            (
                format!("https://music.youtube.com/playlist?list={YT}"),
                yt.clone(),
            ),
            (
                format!("https://www.youtube.com/watch?v=dQw4w9WgXcQ&list={YT}&index=3"),
                yt.clone(),
            ),
            (
                format!("https://music.youtube.com/watch?v=dQw4w9WgXcQ&list={YT}"),
                yt.clone(),
            ),
            (
                format!("https://youtu.be/dQw4w9WgXcQ?list={YT}"),
                yt.clone(),
            ),
            (format!("youtube.com/playlist?list={YT}"), yt.clone()),
            (format!("HTTPS://OPEN.SPOTIFY.COM/playlist/{SP}"), pl.clone()),
            (format!("Spotify:Playlist:{SP}"), pl.clone()),
            (format!("HTTPS://music.youtube.com/playlist?list={YT}"), yt.clone()),
            (
                "https://music.youtube.com/playlist?list=RDCLAK5uy_kmPRjHDECIcuVwnKsx2Ng7fyNgFKWNJFs".into(),
                ImportLink::YouTubePlaylist("RDCLAK5uy_kmPRjHDECIcuVwnKsx2Ng7fyNgFKWNJFs".into()),
            ),
            (
                "https://music.youtube.com/playlist?list=OLAK5uy_kc9BtPp3w_tB0IDf5Tq8_y4Dm4Ec5Yc3c"
                    .into(),
                ImportLink::YouTubePlaylist("OLAK5uy_kc9BtPp3w_tB0IDf5Tq8_y4Dm4Ec5Yc3c".into()),
            ),
        ];
        for (input, want) in cases {
            assert_eq!(parse_link(&input).as_ref(), Ok(&want), "{input}");
        }
    }

    #[test]
    fn rejected_links() {
        let cases = [
            "",
            "   ",
            "merhaba dünya",
            "https://example.com/playlist?list=PLFgquLnL59alCl_2TQvOiD5Vgm1hCaGSI",
            "https://open.spotify.com.evil.com/playlist/37i9dQZF1DXcBWIGoYBM5M",
            "https://evil.com/open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M",
            "https://user@open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M",
            "https://open.spotify.com:8443/playlist/37i9dQZF1DXcBWIGoYBM5M",
            "ftp://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M",
            "https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5",
            "https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M1",
            "https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYB_5M",
            "https://open.spotify.com/track/0KZi2EIPlUGzm75Mcp9MGo",
            "https://open.spotify.com/artist/0lZoBs4Pzo7R89JM9lxwoT",
            "https://open.spotify.com/intl-/playlist/37i9dQZF1DXcBWIGoYBM5M",
            "https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M/extra",
            "spotify:track:0KZi2EIPlUGzm75Mcp9MGo",
            "spotify:playlist:",
            "spotify:playlist:37i9dQZF1DXcBWIGoYBM5M:x",
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            "https://spotify.link/AbCdEf123",
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ&list=RDdQw4w9WgXcQ",
            "https://www.youtube.com/playlist?list=LL",
            "https://www.youtube.com/playlist?list=WL",
            "https://music.youtube.com/playlist?list=LM",
            "https://www.youtube.com/playlist?list=PL<script>",
            "https://www.youtube.com/playlist?list=PLa&list=PLb",
            "https://www.youtube.com/channel/UCxyz?list=PLFgquLnL59alCl_2TQvOiD5Vgm1hCaGSI",
            "https://youtu.be/?list=PLFgquLnL59alCl_2TQvOiD5Vgm1hCaGSI",
            "https://youtu.be/a/b?list=PLFgquLnL59alCl_2TQvOiD5Vgm1hCaGSI",
            "javascript:alert(1)",
        ];
        for input in cases {
            let r = parse_link(input);
            assert!(r.is_err(), "{input} -> {r:?}");
            assert!(!r.unwrap_err().to_string().is_empty());
        }
    }

    #[test]
    fn short_links_ask_for_full_link() {
        for u in [
            "https://spotify.link/AbCdEf123",
            "spotify.app.link/x",
            "https://spoti.fi/x",
        ] {
            let e = parse_link(u).unwrap_err();
            assert_eq!(e.to_string(), SHORT_LINK_MESSAGE, "{u}");
        }
    }

    #[test]
    fn mix_message_is_specific() {
        let e = parse_link("https://www.youtube.com/watch?v=dQw4w9WgXcQ&list=RDdQw4w9WgXcQ")
            .unwrap_err();
        assert!(matches!(e, ImportError::Unsupported(_)));
        assert!(e.to_string().contains("karışım"));
    }
}
