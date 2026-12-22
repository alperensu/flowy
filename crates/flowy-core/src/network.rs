use flowy_store::Store;
use std::sync::{Mutex, OnceLock};

static METERED: OnceLock<Box<dyn Fn() -> bool + Send + Sync>> = OnceLock::new();

/// Called when the network changes; a listener returning false is dropped (its owner is gone).
type Listener = Box<dyn Fn() -> bool + Send>;
static LISTENERS: Mutex<Vec<Listener>> = Mutex::new(Vec::new());

pub fn install_metered_query(query: Box<dyn Fn() -> bool + Send + Sync>) {
    let _ = METERED.set(query);
}

/// Registers `f` to run on every network change (see [`notify_changed`]).
pub fn on_change(f: Listener) {
    LISTENERS.lock().unwrap_or_else(|e| e.into_inner()).push(f);
}

/// The platform reports a network change (Android: Wi-Fi joined or left): waiting downloads
/// look again at once instead of at their next periodic wake-up.
pub fn notify_changed() {
    LISTENERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|f| f());
}

#[cfg(test)]
thread_local! {
    /// Unit tests answer for the calling thread only (the installed query is process-wide).
    pub(crate) static TEST_METERED: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Whether the active network is metered (mobile data). Desktop: never; Android: the platform
/// query installed at startup, and metered while it is not (yet) available.
pub fn metered() -> bool {
    #[cfg(test)]
    if let Some(v) = TEST_METERED.with(std::cell::Cell::get) {
        return v;
    }
    METERED
        .get()
        .map_or(cfg!(target_os = "android"), |query| query())
}

pub fn downloads_allowed(automatic: bool, wifi_only: bool, metered: bool) -> bool {
    !metered || (!automatic && !wifi_only)
}

pub fn stream_quality(store: &Store) -> String {
    let key = if metered() {
        flowy_store::MOBILE_QUALITY_KEY
    } else {
        flowy_store::WIFI_QUALITY_KEY
    };
    store.get(key).unwrap_or_else(|| "auto".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn metered_network_blocks_auto_and_wifi_only_manual_downloads() {
        assert!(!downloads_allowed(true, false, true));
        assert!(!downloads_allowed(false, true, true));
        assert!(downloads_allowed(false, false, true));
        assert!(downloads_allowed(true, true, false));
    }
}
