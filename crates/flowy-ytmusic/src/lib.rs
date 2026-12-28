//! YouTube Music bilgi sağlayıcısı (rustypipe, oturumsuz).

mod account_home;
pub mod auth;
mod client;
pub mod clients;
mod guard;
mod import_api;
pub mod mapping;
mod metadata;
pub mod nodes;
pub mod region;
mod stream;
mod tv_library;
mod visitors;

pub use auth::{AccountCaps, DeviceCode, KeyringStorage, filter_cookies};
pub use client::{DEFAULT_REGION, YtMusic, normalize_query};
pub use guard::{PANIC_MESSAGE, panic_error};
pub use import_api::{FullPlaylist, PLAYLIST_DEADLINE};
pub use mapping::GenericHome;
pub use metadata::video_thumbnails;
pub use nodes::{NodeMemory, failover_url};
pub use stream::{is_stream_url, is_valid_video_id, parse_player_response};
pub use tv_library::{TvLibrary, TvLibraryState};

/// Bu sağlayıcının kimliği; modellerdeki `provider` alanına yazılır.
pub const PROVIDER_ID: &str = "ytmusic";
