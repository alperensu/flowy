use flowy_store::Store;
use serde::{Deserialize, Serialize};

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Eq {
    bands: Vec<f32>,
}

#[test]
fn settings_roundtrip() {
    let s = Store::open_in_memory().unwrap();
    assert_eq!(s.get::<u32>("vol"), None);
    s.set("vol", &7u32).unwrap();
    s.set("vol", &9u32).unwrap();
    assert_eq!(s.get::<u32>("vol"), Some(9));
    let eq = Eq {
        bands: vec![1.0, -2.5],
    };
    s.set("eq", &eq).unwrap();
    assert_eq!(s.get::<Eq>("eq"), Some(eq));
    assert_eq!(s.get::<String>("vol"), None); // type mismatch
}

#[test]
fn file_store_persists_and_migrates() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sub").join("flowy.db");
    {
        let s = Store::open(&path).unwrap();
        s.set("k", &"v").unwrap();
    }
    let s = Store::open(&path).unwrap();
    assert_eq!(s.get::<String>("k").as_deref(), Some("v"));
}

#[test]
fn newer_database_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("flowy.db");
    drop(Store::open(&path).unwrap());
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.pragma_update(None, "user_version", 999).unwrap();
    drop(conn);
    assert!(Store::open(&path).is_err());
}

#[test]
fn remove_settings_deletes_only_given_keys() {
    let s = Store::open_in_memory().unwrap();
    s.set("a", &1u32).unwrap();
    s.set("b", &2u32).unwrap();
    s.remove_settings(&["a", "missing"]).unwrap();
    assert_eq!(s.get::<u32>("a"), None);
    assert_eq!(s.get::<u32>("b"), Some(2));
}

#[test]
fn set_settings_writes_all_and_setting_len_measures() {
    let s = Store::open_in_memory().unwrap();
    s.set_settings(&[("a", serde_json::json!(1)), ("b", serde_json::json!("xyz"))])
        .unwrap();
    assert_eq!(s.get::<u32>("a"), Some(1));
    assert_eq!(s.get::<String>("b").as_deref(), Some("xyz"));
    assert_eq!(s.setting_len("b"), Some(5));
    assert_eq!(s.setting_len("missing"), None);
}
