//! Local music library, independent of the platform: folder scanner, tag reader, cover
//! thumbnails and safe file access. No UI and no playback; the app and audio layers call
//! [`LocalLibrary`].

mod access;
mod cover;
mod error;
mod library;
mod scanner;
mod tags;
#[cfg(feature = "watch")]
mod watch;

pub use access::{canonical_root, is_link_like, open_under_root, validate_rel};
pub use cover::{MAX_INPUT_PIXELS, StoredCover, THUMB_MAX_PX, cover_path, store_cover};
pub use error::LocalError;
pub use library::{LocalLibrary, OpenedTrack};
pub use scanner::{
    BATCH_SIZE, DEFAULT_WORKERS, MAX_DEPTH, ScanOptions, ScanPhase, ScanProgress, ScanReport,
    scan_root,
};
pub use tags::{
    MAX_ARTISTS, MAX_COVER_BYTES, MAX_FIELD_CHARS, ParsedTags, container_for_ext, read_tags,
};
#[cfg(feature = "watch")]
pub use watch::{DEBOUNCE, RootWatcher, watch_root};
