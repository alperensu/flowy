//! Discord bağlantılarında ve uygulama açılışında kullanılan doğrulanmış hedefler.

pub const RELAY_ORIGIN: &str = "https://flowy-sayac.alperensu.workers.dev";
pub const MAX_PROTOCOL_BYTES: usize = "flowy://album/MPREb_".len() + 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Song,
    Artist,
    Album,
}

impl Kind {
    pub fn wire(self) -> &'static str {
        match self {
            Self::Song => "sarki",
            Self::Artist => "sanatci",
            Self::Album => "album",
        }
    }

    pub fn accepts(self, id: &str) -> bool {
        match self {
            Self::Song => flowy_core::is_video_id(id),
            Self::Artist => flowy_core::is_channel_id(id),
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
        ] {
            assert!(DeepLink::parse(uri).is_none(), "{uri:?}");
        }
    }
}
