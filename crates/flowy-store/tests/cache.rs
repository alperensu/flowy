use flowy_store::Store;
use std::sync::{
    Arc,
    atomic::{AtomicI64, Ordering},
};

#[test]
fn cache_ttl() {
    let t = Arc::new(AtomicI64::new(1000));
    let clock = t.clone();
    let s = Store::open_in_memory()
        .unwrap()
        .with_clock(Arc::new(move || clock.load(Ordering::SeqCst)));
    s.cache_put("k", "v", 60).unwrap();
    assert_eq!(s.cache_get("k").as_deref(), Some("v"));
    t.store(1059, Ordering::SeqCst);
    assert_eq!(s.cache_get("k").as_deref(), Some("v"));
    t.store(1060, Ordering::SeqCst);
    assert_eq!(s.cache_get("k"), None);
    s.cache_put("k", "w", 60).unwrap();
    assert_eq!(s.cache_get("k").as_deref(), Some("w"));
}
