use flowy_store::Store;
use std::sync::OnceLock;

static METERED: OnceLock<Box<dyn Fn() -> bool + Send + Sync>> = OnceLock::new();

pub fn install_metered_query(query: Box<dyn Fn() -> bool + Send + Sync>) {
    let _ = METERED.set(query);
}

pub fn metered() -> bool {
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
