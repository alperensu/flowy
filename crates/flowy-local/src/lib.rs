//! Local music library, independent of the platform: folder scanner, tag reader, cover
//! thumbnails and safe file access. No UI and no playback; the app and audio layers call
//! [`LocalLibrary`].

mod access;
mod cover;
mod error;
mod library;
pub mod saf;
mod scanner;
mod tags;
#[cfg(feature = "watch")]
mod watch;

pub use access::{is_link_like, validate_rel};
pub use cover::{MAX_INPUT_PIXELS, THUMB_MAX_PX, cover_path};
pub use error::LocalError;
pub use library::{LocalLibrary, OpenedTrack, file_key};
pub use scanner::{
    BATCH_SIZE, DEFAULT_WORKERS, MAX_DEPTH, ScanOptions, ScanPhase, ScanProgress, ScanReport,
};
pub use tags::{
    MAX_ARTISTS, MAX_COVER_BYTES, MAX_FIELD_CHARS, MAX_ID3_TAG_BYTES, ParsedTags, container_for_ext,
};
#[cfg(feature = "watch")]
pub use watch::{DEBOUNCE, RootWatcher, watch_root};
