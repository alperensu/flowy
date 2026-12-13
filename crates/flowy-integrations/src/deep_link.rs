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
    /// Birlikte dinleme daveti: kimlik, `s2.` ile başlayan ASCII jetondur.
    Join,
}

impl Kind {
    pub fn wire(self) -> &'static str {
        match self {
            Self::Song => "sarki",
            Self::Artist => "sanatci",
            Self::Album => "album",
            Self::Join => "katil",
        }
    }

    pub fn accepts(self, id: &str) -> bool {
        match self {
            Self::Song => flowy_core::is_video_id(id),
            Self::Artist => flowy_core::is_channel_id(id),
            Self::Join => join_token_valid(id),
            Self::Album => id.strip_prefix("MPREb_").is_some_and(|rest| {
                (1..=64).contains(&rest.len())
                    && rest
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            }),
        }
    }

    pub fn web_url(self, id: &str) -> Option<String> {
        self.accepts(id)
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
            "sarki" => Kind::Song,
            "sanatci" => Kind::Artist,
            "album" => Kind::Album,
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
    fn join_token_length_limits() {
        let max = format!("s2.{}", "a".repeat(JOIN_TOKEN_MAX - 3));
        assert!(DeepLink::parse(&format!("flowy://katil/{max}")).is_some());
        assert!(DeepLink::parse(&format!("flowy://katil/{max}a")).is_none());
        let link = DeepLink::parse(&format!("flowy://katil/{max}")).unwrap();
        assert!(link.protocol_url().len() <= MAX_PROTOCOL_BYTES);
    }
}
