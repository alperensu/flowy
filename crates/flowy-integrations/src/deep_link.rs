//! Discord bağlantılarında ve uygulama açılışında kullanılan doğrulanmış hedefler.

pub const RELAY_ORIGIN: &str = "https://flowy-sayac.alperensu.workers.dev";
/// Birlikte dinleme jetonunun en uzun hâli (`listen_together::live::JETON_AZAMI` ile aynı sınır).
pub const JOIN_TOKEN_MAX: usize = 128;
pub const MAX_PROTOCOL_BYTES: usize = "flowy://katil/".len() + JOIN_TOKEN_MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Song,
    Artist,
    Album,
    Playlist,
    /// Birlikte dinleme daveti: kimlik, `s2.` ile başlayan ASCII jetondur.
    Join,
}

impl Kind {
    pub fn wire(self) -> &'static str {
        match self {
            Self::Song => "sarki",
            Self::Artist => "sanatci",
            Self::Album => "album",
            Self::Playlist => "liste",
            Self::Join => "katil",
        }
    }

    pub fn accepts(self, id: &str) -> bool {
        match self {
            Self::Song => flowy_core::is_video_id(id),
            Self::Artist => flowy_core::is_channel_id(id),
            Self::Join => join_token_valid(id),
            Self::Playlist => playlist_id_valid(id),
            Self::Album => id.strip_prefix("MPREb_").is_some_and(|rest| {
                (1..=64).contains(&rest.len())
                    && rest
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            }),
        }
    }

    pub fn web_url(self, id: &str) -> Option<String> {
        (self != Self::Playlist && self.accepts(id))
            .then(|| format!("{RELAY_ORIGIN}/ac?t={}&id={id}", self.wire()))
    }
}

/// Bağlantıya konabilen jeton: `s2.` önekli, 1..=128 bayt, yalnız `[0-9A-Za-z._-]`
/// (sunucudaki `/ac?t=katil` doğrulamasıyla birebir aynı).
pub fn join_token_valid(id: &str) -> bool {
    id.len() <= JOIN_TOKEN_MAX
        && id.len() > "s2.".len()
        && id.starts_with("s2.")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeepLink {
    pub kind: Kind,
    pub id: String,
}

impl DeepLink {
    pub fn parse(input: &str) -> Option<Self> {
        if input.len() > MAX_PROTOCOL_BYTES {
            return None;
        }
        let (kind, id) = input.strip_prefix("flowy://")?.split_once('/')?;
        let kind = match kind {
            "sarki" | "track" => Kind::Song,
            "sanatci" | "artist" => Kind::Artist,
            "album" => Kind::Album,
            "liste" | "playlist" => Kind::Playlist,
            "katil" => Kind::Join,
            _ => return None,
        };
        kind.accepts(id).then(|| Self {
            kind,
            id: id.into(),
        })
    }

    pub fn protocol_url(&self) -> String {
        format!("flowy://{}/{}", self.kind.wire(), self.id)
    }
}

/// YouTube listelerinin sınırlı kimlik biçimi. Yerel rota/URI kabul edilmez.
fn playlist_id_valid(id: &str) -> bool {
    (12..=120).contains(&id.len())
        && ["PL", "OLAK5uy_", "RD", "UU", "FL"]
            .iter()
            .any(|prefix| id.starts_with(prefix))
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// ACTION_SEND yalnız tek bir YouTube HTTPS adresini kabul eder.
/// Başlık içeren paylaşımlarda URL tek bir boşlukla ayrılmış sözcük olabilir.
pub fn parse_shared_text(text: &str) -> Option<DeepLink> {
    if text.len() > 4096
        || text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return None;
    }
    let mut links = text.split_whitespace().filter(|s| s.contains("://"));
    let raw = links.next()?;
    if links.next().is_some()
        || !raw.starts_with("https://")
        || raw.bytes().any(|b| matches!(b, b'%' | b'\\' | b'#' | b'@'))
    {
        return None;
    }
    // Ham yetke eşleşmesi, URL normalizasyonu öncesinde port, userinfo ve benzer alanları reddeder.
    let authority = raw.strip_prefix("https://")?.split('/').next()?;
    if !matches!(
        authority,
        "youtube.com" | "www.youtube.com" | "m.youtube.com" | "music.youtube.com" | "youtu.be"
    ) {
        return None;
    }
    let url = url::Url::parse(raw).ok()?;
    // Nokta-segmenti ve tekrar eden parametrelerin normalizasyonuna izin verme.
    let raw_path = raw
        .strip_prefix("https://")?
        .strip_prefix(authority)?
        .split('?')
        .next()?;
    if raw_path != url.path() {
        return None;
    }
    let mut video = None;
    let mut list = None;
    for (key, value) in url.query_pairs() {
        match key.as_ref() {
            "v" => {
                if video.is_some() || !Kind::Song.accepts(&value) {
                    return None;
                }
                video = Some(value.into_owned());
            }
            "list" => {
                if list.is_some()
                    || !(Kind::Playlist.accepts(&value) || Kind::Album.accepts(&value))
                {
                    return None;
                }
                list = Some(value.into_owned());
            }
            _ => {}
        }
    }
    let (kind, id) = if authority == "youtu.be" {
        // `/watch` ile aynı kural: geçerli `list` aynı şarkı hedefinde yok sayılır; `v` yoktur.
        if video.is_some() {
            return None;
        }
        (Kind::Song, url.path().strip_prefix('/')?.to_owned())
    } else {
        match url.path() {
            "/watch" => (Kind::Song, video?),
            "/playlist" => {
                if video.is_some() {
                    return None;
                }
                let id = list?;
                (
                    if Kind::Album.accepts(&id) {
                        Kind::Album
                    } else {
                        Kind::Playlist
                    },
                    id,
                )
            }
            path if video.is_none() && list.is_none() => {
                if let Some(id) = path.strip_prefix("/channel/") {
                    (Kind::Artist, id.to_owned())
                } else if let Some(id) = path.strip_prefix("/browse/") {
                    (
                        if Kind::Album.accepts(id) {
                            Kind::Album
                        } else {
                            Kind::Artist
                        },
                        id.to_owned(),
                    )
                } else {
                    (Kind::Song, path.strip_prefix("/shorts/")?.to_owned())
                }
            }
            _ => return None,
        }
    };
    kind.accepts(&id).then_some(DeepLink { kind, id })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_each_target_and_rejects_ambiguous_urls() {
        for (uri, kind) in [
            ("flowy://sarki/dQw4w9WgXcQ", Kind::Song),
            ("flowy://sanatci/UCabcdefghijklmnopqrstuv", Kind::Artist),
            ("flowy://album/MPREb_x-y_012", Kind::Album),
            (
                "flowy://katil/s2.a1.b2.dQw4w9WgXcQ.0.1.1...._.Ayse-1",
                Kind::Join,
            ),
        ] {
            let link = DeepLink::parse(uri).unwrap();
            assert_eq!(link.kind, kind);
            assert_eq!(link.protocol_url(), uri);
            assert!(kind.web_url(&link.id).unwrap().starts_with(RELAY_ORIGIN));
        }
        for uri in [
            "flowy://sarki/dQw4w9WgXcQ/",
            "flowy://sarki/dQw4w9WgXcQ?x",
            "flowy://sarki/dQw4w9WgXcQ#x",
            "flowy://sarki/dQw4w9WgXcQ%00",
            "flowy://sarki/dQw4w9WgXcQ\n",
            "flowy://sarki/dQw4w9WgXçQ",
            "Flowy://sarki/dQw4w9WgXcQ",
            "https://sarki/dQw4w9WgXcQ",
            "flowy://sarki@album/MPREb_x",
            "flowy://sanatci/dQw4w9WgXcQ",
            "flowy://album/MPREb_",
            "flowy://album/../MPREb_x",
            "flowy://katil/",
            "flowy://katil/s2.",
            "flowy://katil/s1.abc",
            "flowy://katil/abc",
            "flowy://katil/s2.abc/",
            "flowy://katil/s2.abc?x=1",
            "flowy://katil/s2.abc%41",
            "flowy://katil/s2.abç",
            "flowy://katil/s2.a b",
            "flowy://katil/s2.<script>",
        ] {
            assert!(DeepLink::parse(uri).is_none(), "{uri:?}");
        }
    }

    #[test]
    fn youtube_share_targets_are_strict() {
        for (input, kind) in [
            ("https://youtu.be/dQw4w9WgXcQ?si=123", Kind::Song),
            (
                "https://youtu.be/dQw4w9WgXcQ?list=PLabcdefghijklmnopqrstuvwxyz012345",
                Kind::Song,
            ),
            (
                "Başlık https://music.youtube.com/watch?v=dQw4w9WgXcQ&si=abc",
                Kind::Song,
            ),
            (
                "https://www.youtube.com/playlist?list=PLabcdefghijklmnop",
                Kind::Playlist,
            ),
            ("https://music.youtube.com/browse/MPREb_abc", Kind::Album),
            (
                "https://www.youtube.com/channel/UCabcdefghijklmnopqrstuv",
                Kind::Artist,
            ),
        ] {
            assert_eq!(parse_shared_text(input).unwrap().kind, kind);
        }
        for input in [
            "file:///tmp/a",
            "intent://youtube.com/watch?v=dQw4w9WgXcQ",
            "https://youtube.com.evil.test/watch?v=dQw4w9WgXcQ",
            "https://evil.test@youtube.com/watch?v=dQw4w9WgXcQ",
            "https://youtube.com:443/watch?v=dQw4w9WgXcQ",
            "https://www.youtube.com/a/../watch?v=dQw4w9WgXcQ",
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ&v=bbbbbbbbbbb",
            "https://youtu.be/dQw4w9WgXcQ%2f",
            "https://www.youtube.com/playlist?list=local:123",
            "https://youtu.be/dQw4w9WgXcQ https://youtu.be/bbbbbbbbbbb",
        ] {
            assert!(parse_shared_text(input).is_none(), "{input}");
        }
        assert_eq!(
            DeepLink::parse("flowy://liste/PLabcdefghijklmnop")
                .unwrap()
                .kind,
            Kind::Playlist
        );
        assert!(DeepLink::parse("flowy://playlist/../../foo").is_none());
    }

    #[test]
    fn join_token_length_limits() {
        let max = format!("s2.{}", "a".repeat(JOIN_TOKEN_MAX - 3));
        assert!(DeepLink::parse(&format!("flowy://katil/{max}")).is_some());
        assert!(DeepLink::parse(&format!("flowy://katil/{max}a")).is_none());
        let link = DeepLink::parse(&format!("flowy://katil/{max}")).unwrap();
        assert!(link.protocol_url().len() <= MAX_PROTOCOL_BYTES);
    }
}
