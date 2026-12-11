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

#[test]
fn cache_clear_and_scopes() {
    let s = Store::open_in_memory().unwrap();
    s.cache_put_scoped("acc1", "home", "one", 600).unwrap();
    s.cache_put_scoped("acc2", "home", "two", 600).unwrap();
    s.cache_put("home", "unscoped", 600).unwrap();
    assert_eq!(s.cache_get_scoped("acc1", "home").as_deref(), Some("one"));
    assert_eq!(s.cache_get_scoped("acc2", "home").as_deref(), Some("two"));
    assert_eq!(s.cache_get_scoped("acc3", "home"), None);
    assert_eq!(s.cache_get("home").as_deref(), Some("unscoped"));
    s.cache_clear().unwrap();
    assert_eq!(s.cache_get_scoped("acc1", "home"), None);
    assert_eq!(s.cache_get("home"), None);
}
