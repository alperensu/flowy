//! Strict parsing of pasted playlist/album links.

use url::Url;

use crate::error::ImportError;

/// What a pasted link points to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportLink {
    SpotifyPlaylist(String),
    SpotifyAlbum(String),
    YouTubePlaylist(String),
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
