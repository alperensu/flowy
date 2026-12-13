//! Flowy isteğe bağlı entegrasyonları: ListenBrainz ve Last.fm scrobble, Discord Rich
//! Presence. Hepsi varsayılan olarak KAPALIdır. Arayüz yalnızca ayar anahtarlarını
//! ([`keys`]) yazar, [`Integrations`] eylemlerini çağırır ve [`Integrations::status`]
//! değerini gösterir; ayrıntılar README.md içindedir.

pub mod deep_link;
mod discord;
mod http;
mod lastfm;
mod listenbrainz;
mod model;
mod secrets;
mod sender;
mod service;
mod tracker;

pub use discord::{Activity, Party, valid_app_id};
pub use http::{HttpClient, HttpError, HttpRequest, HttpResponse, ReqwestClient};
pub use lastfm::{AuthRequest as LastfmAuthRequest, api_sig as lastfm_api_sig};
pub use model::{Scrobble, ScrobbleTrack, backoff_secs};
pub use secrets::{KeyringSecrets, MemorySecrets, SecretError, SecretStore};
pub use service::{
    DiscordLink, DiscordStatus, IntegrationStatus, Integrations, LinkState, ProviderStatus,
};

/// `flowy-store` ayar anahtarları (JSON; bool veya string).
pub mod keys {
    /// bool, varsayılan false.
    pub const LISTENBRAINZ_ENABLED: &str = "scrobble.listenbrainz.enabled";
    /// bool, varsayılan false.
    pub const LASTFM_ENABLED: &str = "scrobble.lastfm.enabled";
    /// string; kullanıcının kendi Last.fm API anahtarı (gizli değil, ayarda durur).
    pub const LASTFM_API_KEY: &str = "scrobble.lastfm.api_key";
    /// string (salt okunur, bilgi amaçlı): bağlı ListenBrainz kullanıcı adı. Kuyruk bu
    /// hesaba aittir; yalnızca farklı kullanıcı bağlanırsa eski satırlar silinir.
    pub const LISTENBRAINZ_USER: &str = "scrobble.listenbrainz.user";
    /// string (salt okunur, bilgi amaçlı): bağlı Last.fm kullanıcı adı.
    pub const LASTFM_USER: &str = "scrobble.lastfm.user";
    /// bool, varsayılan false.
    pub const DISCORD_ENABLED: &str = "discord.enabled";
    /// string; boş = kapalı. Discord uygulama kimliği (yalnızca rakamlar).
    pub const DISCORD_APP_ID: &str = "discord.app_id";
    /// bool, varsayılan false: duraklatılmışken etkinlik gösterilsin mi.
    pub const DISCORD_SHOW_WHEN_PAUSED: &str = "discord.show_when_paused";
    pub const DISCORD_LISTEN_TOGETHER: &str = "discord.listen_together";
}

/// Flowy'nin yerleşik Discord uygulama kimliği (Discord Developer Portal'daki Flowy uygulaması;
/// büyük resim anahtarı `flowy` olarak yüklenir). `None` olursa Discord etkinliği yalnızca
/// kullanıcı kendi kimliğini (`discord.app_id`) girerse çalışır. Kimlik gizli değildir
/// (her Rich Presence istemcisinde görünür).
pub const DEFAULT_DISCORD_APP_ID: Option<&str> = Some("1581313092778852457");

/// Kullanılacak Discord uygulama kimliği: ayardaki değer doluysa o, boşsa yerleşik olan.
/// Ayardaki değer geçersizse olduğu gibi döner (durum "kimlik geçersiz" gösterir; sessizce
/// yerleşik kimliğe düşülmez).
pub fn resolve_discord_app_id(stored: &str, default: Option<&str>) -> String {
    let stored = stored.trim();
    if stored.is_empty() {
        default.unwrap_or_default().to_string()
    } else {
        stored.to_string()
    }
}

/// `discord.enabled` varsayılanı: yerleşik kimlik varsa açık, yoksa kapalı.
pub fn discord_enabled_resolved(stored: Option<bool>, default_app: Option<&str>) -> bool {
    stored.unwrap_or(default_app.is_some())
}

/// Arayüzün okuduğu geçerli Discord ayarları (hizmetle aynı çözümleme).
pub fn discord_enabled(store: &flowy_store::Store) -> bool {
    discord_enabled_resolved(
        store.get::<bool>(keys::DISCORD_ENABLED),
        DEFAULT_DISCORD_APP_ID,
    )
}

/// Store kuyruğundaki sağlayıcı adları.
pub(crate) const PROVIDER_LB: &str = "listenbrainz";
pub(crate) const PROVIDER_LF: &str = "lastfm";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_stored_app_id_falls_back_to_the_default() {
        assert_eq!(
            resolve_discord_app_id("", Some("123456789012345678")),
            "123456789012345678"
        );
        assert_eq!(
            resolve_discord_app_id("   ", Some("123456789012345678")),
            "123456789012345678"
        );
        assert_eq!(resolve_discord_app_id("", None), "");
    }

    #[test]
    fn stored_app_id_wins_and_invalid_is_not_replaced() {
        let d = Some("123456789012345678");
        assert_eq!(
            resolve_discord_app_id(" 987654321098765432 ", d),
            "987654321098765432"
        );
        // Geçersiz değer sessizce yerleşik kimliğe dönüşmez.
        assert_eq!(resolve_discord_app_id("abc", d), "abc");
        assert!(!valid_app_id(&resolve_discord_app_id("abc", d)));
    }

    #[test]
    fn discord_default_follows_the_built_in_id() {
        assert!(discord_enabled_resolved(None, Some("1")));
        assert!(!discord_enabled_resolved(None, None));
        assert!(!discord_enabled_resolved(Some(false), Some("1")));
        assert!(discord_enabled_resolved(Some(true), None));
        // Bu derlemede yerleşik kimlik yoksa varsayılan kapalıdır.
        let st = flowy_store::Store::open_in_memory().unwrap();
        assert_eq!(discord_enabled(&st), DEFAULT_DISCORD_APP_ID.is_some());
    }
}
