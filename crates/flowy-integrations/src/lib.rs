//! Flowy isteğe bağlı entegrasyonları: ListenBrainz ve Last.fm scrobble, Discord Rich
//! Presence. Hepsi varsayılan olarak KAPALIdır. Arayüz yalnızca ayar anahtarlarını
//! ([`keys`]) yazar, [`Integrations`] eylemlerini çağırır ve [`Integrations::status`]
//! değerini gösterir; ayrıntılar README.md içindedir.

mod discord;
mod http;
mod lastfm;
mod listenbrainz;
mod model;
mod secrets;
mod sender;
mod service;
mod tracker;

pub use discord::{Activity, valid_app_id};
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
}

/// Store kuyruğundaki sağlayıcı adları.
pub(crate) const PROVIDER_LB: &str = "listenbrainz";
pub(crate) const PROVIDER_LF: &str = "lastfm";
