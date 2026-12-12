//! Sağlayıcıdan bağımsız scrobble verisi.

use flowy_plugin_api::Track;
use serde::{Deserialize, Serialize};

/// Kuyrukta/istekte kullanılan parça bilgisi.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrobbleTrack {
    pub title: String,
    pub artists: Vec<String>,
    pub album: Option<String>,
    pub duration_ms: Option<u64>,
}

impl ScrobbleTrack {
    /// Başlığı veya sanatçısı olmayan parça scrobble edilemez.
    pub fn from_track(t: &Track) -> Option<Self> {
        let title = t.title.trim().to_string();
        let artists: Vec<String> = t
            .artists
            .iter()
            .map(|a| a.name.trim().to_string())
            .filter(|n| !n.is_empty())
            .collect();
        if title.is_empty() || artists.is_empty() {
            return None;
        }
        Some(Self {
            title,
            artists,
            album: t
                .album
                .as_ref()
                .map(|a| a.name.trim().to_string())
                .filter(|n| !n.is_empty()),
            duration_ms: t.duration_ms.filter(|d| *d > 0),
        })
    }

    /// ListenBrainz tek bir sanatçı dizgisi ister.
    pub fn artist_joined(&self) -> String {
        self.artists.join(", ")
    }

    /// Last.fm ana sanatçıyı ister.
    pub fn artist_primary(&self) -> &str {
        &self.artists[0]
    }
}

/// Tamamlanmış bir dinleme.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scrobble {
    pub track: ScrobbleTrack,
    /// Dinlemenin başladığı an (unix saniye).
    pub listened_at: i64,
}

/// Gönderim sonucu (iki sağlayıcı için ortak).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Ok,
    /// Geçici hata (ağ, 5xx, hız sınırı): kayıtlar kalır, geri çekilme uygulanır.
    Retry {
        after_secs: Option<u64>,
    },
    /// Kimlik bilgisi geçersiz: kullanıcı yeniden bağlanana kadar durulur.
    AuthFailed,
    /// Kalıcı ret (kötü istek): kayıt atılır.
    Rejected,
}

/// Başarısız denemeden sonraki bekleme: 30 sn * 2^deneme, en çok 6 saat.
pub fn backoff_secs(attempts: u32) -> u64 {
    30u64.saturating_mul(1u64 << attempts.min(10)).min(6 * 3600)
}
