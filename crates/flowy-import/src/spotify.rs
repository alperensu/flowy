//! Anonymous Spotify reading via the public embed page.
//!
//! `https://open.spotify.com/embed/{playlist|album}/<id>` server-renders a
//! `__NEXT_DATA__` JSON block with the entity name and up to 100 tracks (title, artist
//! names, duration). No account, token or client secret is used; only the entity fields
//! below are deserialised (the page's session fields are never read). For playlists
//! with exactly 100 embed tracks, the regular playlist page is read once for its
//! `music:song_count` meta tag to learn the real total.

use reqwest::Client;
use serde::Deserialize;

use crate::error::ImportError;
use crate::http::{Page, SPOTIFY_HOST, get_page, get_text};
use crate::types::{MAX_ARTISTS, SourceTrack, cap_text};

/// The embed page lists at most this many tracks.
pub const EMBED_TRACK_LIMIT: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpotifyKind {
    Playlist,
    Album,
}

impl SpotifyKind {
    fn path(self) -> &'static str {
        match self {
            SpotifyKind::Playlist => "playlist",
            SpotifyKind::Album => "album",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpotifyList {
    pub title: String,
    /// Playlist owner name or album artist line.
    pub owner: Option<String>,
    pub tracks: Vec<SourceTrack>,
    /// Raw `trackList` length before filtering (used for the 100-cap check).
    pub raw_count: usize,
}

#[derive(Deserialize)]
struct NextData {
    props: Props,
}

#[derive(Deserialize)]
struct Props {
    #[serde(rename = "pageProps")]
    page_props: PageProps,
}

#[derive(Deserialize)]
struct PageProps {
    #[serde(default)]
    status: Option<u16>,
    #[serde(default)]
    state: Option<State>,
}

#[derive(Deserialize)]
struct State {
    data: Data,
}

#[derive(Deserialize)]
struct Data {
    entity: Entity,
}

#[derive(Deserialize)]
struct Entity {
    #[serde(rename = "type", default)]
    kind: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    subtitle: Option<String>,
    /// Deliberately not defaulted: a missing list means the page shape changed.
    /// Entries are decoded one by one so a single odd entry does not fail the page.
    #[serde(rename = "trackList")]
    track_list: Option<BoundedList>,
}

/// A JSON array read element by element: the first [`EMBED_TRACK_LIMIT`] entries are
/// kept, the rest are skipped without being built, but still counted.
struct BoundedList {
    items: Vec<serde_json::Value>,
    raw_count: usize,
}

impl<'de> Deserialize<'de> for BoundedList {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = BoundedList;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an array")
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<BoundedList, A::Error> {
                let mut items = Vec::with_capacity(EMBED_TRACK_LIMIT);
                let mut raw_count = 0;
                loop {
                    if items.len() < EMBED_TRACK_LIMIT {
                        match seq.next_element::<serde_json::Value>()? {
                            Some(v) => items.push(v),
                            None => break,
                        }
                    } else if seq.next_element::<serde::de::IgnoredAny>()?.is_none() {
                        break;
                    }
                    raw_count += 1;
                }
                Ok(BoundedList { items, raw_count })
            }
        }
        d.deserialize_seq(V)
    }
}

#[derive(Deserialize)]
struct EmbedTrack {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    subtitle: Option<String>,
    #[serde(default)]
    duration: Option<u64>,
    #[serde(rename = "entityType", default)]
    entity_type: Option<String>,
    #[serde(default)]
    uri: Option<String>,
}

const NEXT_DATA_OPEN: &str = r#"<script id="__NEXT_DATA__" type="application/json">"#;

fn extract_next_data(html: &str) -> Option<&str> {
    let start = html.find(NEXT_DATA_OPEN)? + NEXT_DATA_OPEN.len();
    let len = html[start..].find("</script>")?;
    Some(&html[start..start + len])
}

/// Embed pages join artists with a comma followed by a no-break space.
fn split_artists(s: &str) -> Vec<String> {
    s.split(",\u{a0}")
        .map(cap_text)
        .filter(|a| !a.is_empty())
        .take(MAX_ARTISTS)
        .collect()
}

fn shape_changed() -> ImportError {
    ImportError::Parse("Spotify sayfa yapısı değişmiş".into())
}

/// Parses an embed page. `Ok(None)` when the page reports the entity as missing.
pub fn parse_embed(html: &str, kind: SpotifyKind) -> Result<Option<SpotifyList>, ImportError> {
    let json = extract_next_data(html).ok_or_else(shape_changed)?;
    let data: NextData = serde_json::from_str(json).map_err(|_| shape_changed())?;
    let pp = data.props.page_props;
    if pp.status == Some(404) {
        return Ok(None);
    }
    let Some(state) = pp.state else {
        return Err(shape_changed());
    };
    let e = state.data.entity;
    if let Some(k) = &e.kind
        && k != kind.path()
    {
        return Err(ImportError::Parse(
            "Spotify beklenmeyen içerik türü döndürdü".into(),
        ));
    }
    let title = e
        .name
        .or(e.title)
        .map(|t| cap_text(&t))
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| "Spotify listesi".into());
    let owner = e.subtitle.map(|s| cap_text(&s)).filter(|s| !s.is_empty());
    let album = (kind == SpotifyKind::Album).then(|| title.clone());
    let list = e.track_list.ok_or_else(shape_changed)?;
    let raw_count = list.raw_count;
    let tracks = list
        .items
        .into_iter()
        .filter_map(|v| serde_json::from_value::<EmbedTrack>(v).ok())
        .filter(|t| t.entity_type.as_deref().is_none_or(|k| k == "track"))
        .filter_map(|t| {
            let title = cap_text(&t.title?);
            if title.is_empty() {
                return None;
            }
            Some(SourceTrack {
                title,
                artists: t.subtitle.as_deref().map(split_artists).unwrap_or_default(),
                album: album.clone(),
                duration_ms: t.duration.filter(|d| *d > 0),
                isrc: None,
                spotify_id: t
                    .uri
                    .as_deref()
                    .and_then(crate::link::track_id)
                    .map(str::to_owned),
            })
        })
        .collect();
    Ok(Some(SpotifyList {
        title,
        owner,
        tracks,
        raw_count,
    }))
}

#[derive(Deserialize)]
struct TrackNextData {
    props: TrackProps,
}

#[derive(Deserialize)]
struct TrackProps {
    #[serde(rename = "pageProps")]
    page_props: TrackPageProps,
}

#[derive(Deserialize)]
struct TrackPageProps {
    #[serde(default)]
    status: Option<u16>,
    #[serde(default)]
    state: Option<TrackState>,
}

#[derive(Deserialize)]
struct TrackState {
    data: TrackData,
}

#[derive(Deserialize)]
struct TrackData {
    entity: TrackEntity,
}

#[derive(Deserialize)]
struct TrackEntity {
    #[serde(rename = "type", default)]
    kind: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    title: Option<String>,
    /// At most [`MAX_ARTISTS`] are built; the rest are skipped while parsing.
    #[serde(default, deserialize_with = "bounded_artists")]
    artists: Vec<TrackArtist>,
    #[serde(default)]
    subtitle: Option<String>,
    #[serde(default)]
    duration: Option<u64>,
}

#[derive(Deserialize)]
struct TrackArtist {
    #[serde(default)]
    name: Option<String>,
}

/// A JSON value read only as an optional string: anything else is skipped with
/// `IgnoredAny` (nothing is built for it).
struct LooseStr(Option<String>);

impl<'de> Deserialize<'de> for LooseStr {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(Loose(|s: Option<String>| LooseStr(s)))
    }
}

/// One artist entry: only its `name` string is built; other fields and odd entries are
/// skipped with `IgnoredAny`.
struct LooseArtist(Option<String>);

impl<'de> Deserialize<'de> for LooseArtist {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = LooseArtist;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an artist")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut m: A,
            ) -> Result<LooseArtist, A::Error> {
                let mut name = None;
                while let Some(k) = m.next_key::<LooseStr>()? {
                    if name.is_none() && k.0.as_deref() == Some("name") {
                        name = m.next_value::<LooseStr>()?.0;
                    } else {
                        m.next_value::<serde::de::IgnoredAny>()?;
                    }
                }
                Ok(LooseArtist(name))
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<LooseArtist, A::Error> {
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                Ok(LooseArtist(None))
            }
            fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<LooseArtist, E> {
                Ok(LooseArtist(None))
            }
            fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<LooseArtist, E> {
                Ok(LooseArtist(None))
            }
            fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<LooseArtist, E> {
                Ok(LooseArtist(None))
            }
            fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<LooseArtist, E> {
                Ok(LooseArtist(None))
            }
            fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<LooseArtist, E> {
                Ok(LooseArtist(None))
            }
            fn visit_unit<E: serde::de::Error>(self) -> Result<LooseArtist, E> {
                Ok(LooseArtist(None))
            }
        }
        d.deserialize_any(V)
    }
}

/// Visitor for [`LooseStr`]: strings are kept, everything else is skipped.
struct Loose<F>(F);

impl<'de, T, F: FnOnce(Option<String>) -> T> serde::de::Visitor<'de> for Loose<F> {
    type Value = T;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("any value")
    }
    fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<T, E> {
        Ok((self.0)(Some(v.to_owned())))
    }
    fn visit_string<E: serde::de::Error>(self, v: String) -> Result<T, E> {
        Ok((self.0)(Some(v)))
    }
    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut m: A) -> Result<T, A::Error> {
        while m
            .next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>()?
            .is_some()
        {}
        Ok((self.0)(None))
    }
    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<T, A::Error> {
        while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
        Ok((self.0)(None))
    }
    fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<T, E> {
        Ok((self.0)(None))
    }
    fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<T, E> {
        Ok((self.0)(None))
    }
    fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<T, E> {
        Ok((self.0)(None))
    }
    fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<T, E> {
        Ok((self.0)(None))
    }
    fn visit_unit<E: serde::de::Error>(self) -> Result<T, E> {
        Ok((self.0)(None))
    }
}

/// Reads an `artists` array keeping the first [`MAX_ARTISTS`] named entries; the rest
/// are skipped with `IgnoredAny` and no per-entry value tree is ever built.
fn bounded_artists<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<TrackArtist>, D::Error> {
    struct V;
    impl<'de> serde::de::Visitor<'de> for V {
        type Value = Vec<TrackArtist>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("an array")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> Result<Vec<TrackArtist>, A::Error> {
            let mut out = Vec::new();
            loop {
                if out.len() < MAX_ARTISTS {
                    match seq.next_element::<LooseArtist>()? {
                        Some(LooseArtist(Some(name))) => out.push(TrackArtist { name: Some(name) }),
                        Some(LooseArtist(None)) => {}
                        None => break,
                    }
                } else if seq.next_element::<serde::de::IgnoredAny>()?.is_none() {
                    break;
                }
            }
            Ok(out)
        }
        fn visit_unit<E: serde::de::Error>(self) -> Result<Vec<TrackArtist>, E> {
            Ok(vec![])
        }
    }
    d.deserialize_any(V)
}

/// Parses a track embed page (`/embed/track/<id>`): title, artists, duration.
/// `Ok(None)` when the page reports the track as missing.
pub fn parse_track_embed(html: &str) -> Result<Option<SourceTrack>, ImportError> {
    let json = extract_next_data(html).ok_or_else(shape_changed)?;
    let data: TrackNextData = serde_json::from_str(json).map_err(|_| shape_changed())?;
    let pp = data.props.page_props;
    if pp.status == Some(404) {
        return Ok(None);
    }
    let e = pp.state.ok_or_else(shape_changed)?.data.entity;
    if e.kind.as_deref().is_some_and(|k| k != "track") {
        return Err(ImportError::Parse(
            "Spotify beklenmeyen içerik türü döndürdü".into(),
        ));
    }
    let title = cap_text(&e.name.or(e.title).unwrap_or_default());
    if title.is_empty() {
        return Ok(None);
    }
    let mut artists: Vec<String> = e
        .artists
        .into_iter()
        .filter_map(|a| a.name)
        .map(|a| cap_text(&a))
        .filter(|a| !a.is_empty())
        .take(MAX_ARTISTS)
        .collect();
    if artists.is_empty() {
        artists = e.subtitle.as_deref().map(split_artists).unwrap_or_default();
    }
    Ok(Some(SourceTrack {
        title,
        artists,
        album: None,
        duration_ms: e.duration.filter(|d| *d > 0),
        isrc: None,
        spotify_id: None,
    }))
}

/// Outcome of reading one track page.
#[derive(Debug, Clone, PartialEq)]
pub enum TrackRead {
    Found(SourceTrack),
    /// Spotify has no such track (or no title): not retried.
    Missing,
    /// HTTP 429 with the server's wait, if given.
    RateLimited(Option<std::time::Duration>),
    /// Network trouble: worth retrying.
    Transient(ImportError),
    /// The page could not be understood: not retried.
    Permanent(ImportError),
}

/// One track's metadata from its public embed page.
pub async fn fetch_track(client: &Client, id: &str) -> TrackRead {
    if !crate::link::is_spotify_id(id) {
        return TrackRead::Missing;
    }
    let url = format!("https://{SPOTIFY_HOST}/embed/track/{id}");
    match get_page(client, &url).await {
        Ok(Page::Body(html)) => match parse_track_embed(&html) {
            Ok(Some(mut t)) => {
                t.spotify_id = Some(id.to_owned());
                TrackRead::Found(t)
            }
            Ok(None) => TrackRead::Missing,
            Err(e) => TrackRead::Permanent(e),
        },
        Ok(Page::NotFound) => TrackRead::Missing,
        Ok(Page::RateLimited(d)) => TrackRead::RateLimited(d),
        Err(e @ ImportError::Network(_)) => TrackRead::Transient(e),
        Err(e) => TrackRead::Permanent(e),
    }
}

/// Reads `<meta name="music:song_count" content="N"/>` from a playlist page.
pub fn parse_song_count(html: &str) -> Option<u32> {
    const KEY: &str = r#"name="music:song_count" content=""#;
    let start = html.find(KEY)? + KEY.len();
    let len = html[start..].find('"')?;
    html[start..start + len].parse().ok()
}

pub async fn fetch_list(
    client: &Client,
    kind: SpotifyKind,
    id: &str,
) -> Result<SpotifyList, ImportError> {
    let url = format!("https://{SPOTIFY_HOST}/embed/{}/{id}", kind.path());
    let html = get_text(client, &url).await?.ok_or(ImportError::NotFound)?;
    parse_embed(&html, kind)?.ok_or(ImportError::NotFound)
}

/// Best-effort total track count for a playlist; `None` on any failure.
pub async fn fetch_playlist_total(client: &Client, id: &str) -> Option<u32> {
    let url = format!("https://{SPOTIFY_HOST}/playlist/{id}");
    let html = get_text(client, &url).await.ok()??;
    parse_song_count(&html)
}

/// Total (if known) and whether the fetched list is incomplete.
pub fn truncation(fetched: usize, total: Option<u32>) -> (Option<u32>, bool) {
    match total {
        Some(t) if (t as usize) >= fetched => (Some(t), (t as usize) > fetched),
        // Unknown or inconsistent total: a full embed page means there may be more.
        _ => (None, fetched >= EMBED_TRACK_LIMIT),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_data_extraction() {
        let html = r#"<p>x</p><script id="__NEXT_DATA__" type="application/json">{"a":1}</script>"#;
        assert_eq!(extract_next_data(html), Some(r#"{"a":1}"#));
        assert_eq!(extract_next_data("<html></html>"), None);
    }

    #[test]
    fn artists_split_on_nbsp_comma() {
        assert_eq!(
            split_artists("Don Toliver,\u{a0}Tame Impala,\u{a0}FKA twigs"),
            vec!["Don Toliver", "Tame Impala", "FKA twigs"]
        );
        // A plain comma inside one artist name is kept.
        assert_eq!(
            split_artists("Tyler, The Creator"),
            vec!["Tyler, The Creator"]
        );
    }

    #[test]
    fn song_count_meta() {
        let html = r#"<meta name="music:song_count" content="150"/><meta name="x" content="1"/>"#;
        assert_eq!(parse_song_count(html), Some(150));
        assert_eq!(parse_song_count("<meta/>"), None);
        assert_eq!(
            parse_song_count(r#"<meta name="music:song_count" content="abc"/>"#),
            None
        );
    }

    #[test]
    fn truncation_rules() {
        assert_eq!(truncation(100, Some(150)), (Some(150), true));
        assert_eq!(truncation(50, Some(50)), (Some(50), false));
        assert_eq!(truncation(100, None), (None, true));
        assert_eq!(truncation(42, None), (None, false));
        // Inconsistent page data falls back to the embed heuristic.
        assert_eq!(truncation(100, Some(10)), (None, true));
    }

    #[test]
    fn missing_track_list_is_shape_error() {
        let html = r#"<script id="__NEXT_DATA__" type="application/json">{"props":{"pageProps":{"state":{"data":{"entity":{"type":"playlist","name":"A","tracks":[]}}}}}}</script>"#;
        let e = parse_embed(html, SpotifyKind::Playlist).unwrap_err();
        assert!(e.to_string().contains("yapısı değişmiş"), "{e}");
    }

    #[test]
    fn raw_count_includes_skipped_entries_and_caps() {
        let mut entries: Vec<String> = (0..120)
            .map(|i| {
                format!(r#"{{"title":"T{i}","subtitle":"A","duration":1000,"entityType":"track"}}"#)
            })
            .collect();
        entries[0] = r#"{"title":"Ep","entityType":"episode"}"#.into();
        entries[1] = r#"{"title":"","entityType":"track"}"#.into();
        entries[2] = r#"{"title":"Odd","duration":"long"}"#.into();
        let long = "x".repeat(1000);
        entries[3] = format!(
            r#"{{"title":"{long}","subtitle":"{}"}}"#,
            vec!["A"; 50].join(",\\u00a0")
        );
        let html = format!(
            r#"<script id="__NEXT_DATA__" type="application/json">{{"props":{{"pageProps":{{"state":{{"data":{{"entity":{{"type":"playlist","name":"{long}","trackList":[{}]}}}}}}}}}}}}</script>"#,
            entries.join(",")
        );
        let l = parse_embed(&html, SpotifyKind::Playlist).unwrap().unwrap();
        assert_eq!(l.raw_count, 120);
        assert_eq!(l.tracks.len(), EMBED_TRACK_LIMIT - 3);
        assert_eq!(l.title.chars().count(), crate::types::MAX_TEXT_CHARS);
        assert_eq!(
            l.tracks[0].title.chars().count(),
            crate::types::MAX_TEXT_CHARS
        );
        assert_eq!(l.tracks[0].artists.len(), MAX_ARTISTS);
        assert_eq!(truncation(l.raw_count, None), (None, true));
    }

    #[test]
    fn track_embed_page() {
        let html = r#"<html><script id="__NEXT_DATA__" type="application/json">{"props":{"pageProps":{"state":{"data":{"entity":{"type":"track","name":"Never Gonna Give You Up","artists":[{"name":"Rick Astley","uri":"spotify:artist:x"},{"name":" "}],"duration":213560}}}}}}</script>"#;
        let t = parse_track_embed(html).unwrap().unwrap();
        assert_eq!(t.title, "Never Gonna Give You Up");
        assert_eq!(t.artists, vec!["Rick Astley"]);
        assert_eq!(t.duration_ms, Some(213_560));
        let gone = r#"<script id="__NEXT_DATA__" type="application/json">{"props":{"pageProps":{"status":404}}}</script>"#;
        assert_eq!(parse_track_embed(gone).unwrap(), None);
        let album = r#"<script id="__NEXT_DATA__" type="application/json">{"props":{"pageProps":{"state":{"data":{"entity":{"type":"album","name":"A"}}}}}}</script>"#;
        assert!(parse_track_embed(album).is_err());
        assert!(parse_track_embed("<html></html>").is_err());
    }

    #[test]
    fn track_embed_artists_are_bounded_while_parsing() {
        let many = (0..5000)
            .map(|i| format!(r#"{{"name":"A{i}"}}"#))
            .collect::<Vec<_>>()
            .join(",");
        let html = format!(
            r#"<script id="__NEXT_DATA__" type="application/json">{{"props":{{"pageProps":{{"state":{{"data":{{"entity":{{"type":"track","name":"T","artists":[7,{{"name":3,"x":[[1]]}},{{"deep":{{"a":[1,2,{{"b":"c"}}]}},"name":"Önce","name":"tekrar"}},{many}],"duration":1}}}}}}}}}}}}</script>"#
        );
        let t = parse_track_embed(&html).unwrap().unwrap();
        // The odd first entry is dropped; at most MAX_ARTISTS are kept.
        assert_eq!(t.artists.len(), MAX_ARTISTS);
        // Odd entries and a non-string name are skipped; other fields are ignored.
        assert_eq!(t.artists[0], "Önce");
        assert_eq!(t.artists[1], "A0");
    }

    #[test]
    fn wrong_kind_is_parse_error() {
        let html = r#"<script id="__NEXT_DATA__" type="application/json">{"props":{"pageProps":{"state":{"data":{"entity":{"type":"album","name":"A","trackList":[]}}}}}}</script>"#;
        assert!(matches!(
            parse_embed(html, SpotifyKind::Playlist),
            Err(ImportError::Parse(_))
        ));
        assert!(parse_embed(html, SpotifyKind::Album).unwrap().is_some());
    }

    #[test]
    fn embed_track_uri_becomes_the_spotify_id() {
        let html = r#"<html><script id="__NEXT_DATA__" type="application/json">{"props":{"pageProps":{"state":{"data":{"entity":{"type":"playlist","name":"L","trackList":[{"title":"A","subtitle":"B","duration":1000,"entityType":"track","uri":"spotify:track:4aawyAB9vmqN3uQ7FjRGTy"},{"title":"C","subtitle":"D","duration":1000,"entityType":"track"}]}}}}}}</script>"#;
        let l = parse_embed(html, SpotifyKind::Playlist).unwrap().unwrap();
        assert_eq!(
            l.tracks[0].spotify_id.as_deref(),
            Some("4aawyAB9vmqN3uQ7FjRGTy")
        );
        assert_eq!(l.tracks[1].spotify_id, None);
    }
}
