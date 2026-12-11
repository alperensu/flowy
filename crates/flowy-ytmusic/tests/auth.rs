//! Oturum depolama testleri (çevrimdışı; sahte keyring arka ucu).

use flowy_ytmusic::auth::{KEYRING_ACCOUNT, KEYRING_SERVICE, validate_verification_url};
use flowy_ytmusic::{KeyringStorage, YtMusic};
use rustypipe::cache::CacheStorage;
use serde_json::{Value, json};

fn mock_entry() -> keyring::Entry {
    keyring::set_default_credential_builder(keyring::mock::default_credential_builder());
    keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT).unwrap()
}

fn sample_cache() -> String {
    json!({
        "clients": {},
        "deobf": {"last_update": "2026-01-01T00:00:00Z"},
        "oauth_token": {
            "access_token": "ya29.SECRET_ACCESS",
            "refresh_token": "1//SECRET_REFRESH",
            "expires": "2030-01-01T00:00:00Z"
        },
    })
    .to_string()
}

#[test]
fn secrets_go_to_keyring_not_to_file() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("rustypipe_cache.json");
    let entry = mock_entry();
    let st = KeyringStorage::new(&file, entry);

    st.write(&sample_cache());

    let on_disk = std::fs::read_to_string(&file).unwrap();
    assert!(!on_disk.contains("access_token"), "{on_disk}");
    assert!(!on_disk.contains("refresh_token"), "{on_disk}");
    assert!(!on_disk.contains("SECRET"), "{on_disk}");
    assert!(
        on_disk.contains("deobf"),
        "gizli olmayan kısım dosyada kalmalı"
    );

    // Okuma, gizli kısmı anahtar deposundan geri birleştirir.
    let merged: Value = serde_json::from_str(&st.read().unwrap()).unwrap();
    assert_eq!(merged["oauth_token"]["refresh_token"], "1//SECRET_REFRESH");
    assert!(merged.get("deobf").is_some());
}

#[test]
fn write_without_secrets_keeps_existing_keyring_entry() {
    let dir = tempfile::tempdir().unwrap();
    let st = KeyringStorage::new(dir.path().join("c.json"), mock_entry());
    st.write(&sample_cache());
    st.write(&json!({"clients": {}}).to_string());
    let merged: Value = serde_json::from_str(&st.read().unwrap()).unwrap();
    assert!(merged.get("oauth_token").is_some());
}

#[test]
fn legacy_plaintext_secrets_are_migrated_out_of_file() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("c.json");
    std::fs::write(&file, sample_cache()).unwrap();
    let st = KeyringStorage::new(&file, mock_entry());

    let merged: Value = serde_json::from_str(&st.read().unwrap()).unwrap();
    assert_eq!(merged["oauth_token"]["access_token"], "ya29.SECRET_ACCESS");
    let on_disk = std::fs::read_to_string(&file).unwrap();
    assert!(!on_disk.contains("access_token") && !on_disk.contains("refresh_token"));
}

#[test]
fn missing_file_and_keyring_reads_none() {
    let dir = tempfile::tempdir().unwrap();
    let st = KeyringStorage::new(dir.path().join("none.json"), mock_entry());
    assert!(st.read().is_none());
}

#[test]
fn keyring_write_read_delete_roundtrip() {
    let e = mock_entry();
    e.set_password("x").unwrap();
    assert_eq!(e.get_password().unwrap(), "x");
    e.delete_credential().unwrap();
    assert!(matches!(e.get_password(), Err(keyring::Error::NoEntry)));
}

#[test]
fn verification_url_accepts_only_https_google_or_youtube() {
    for ok in [
        "https://www.google.com/device",
        "https://google.com/device",
        "google.com/device",
        "https://www.youtube.com/activate",
        "https://accounts.google.com/o/oauth2/device/usercode",
    ] {
        assert!(validate_verification_url(ok).is_ok(), "{ok}");
    }
    for bad in [
        "http://www.google.com/device",
        "https://evil.com/device",
        "https://google.com.evil.com/device",
        "https://notgoogle.com/device",
        "https://google.com@evil.com/device",
        "https://user:pw@google.com/device",
        "https://google.com:8443/device",
        "javascript:alert(1)",
        "file:///c:/windows",
        "",
    ] {
        assert!(validate_verification_url(bad).is_err(), "{bad}");
    }
}

#[tokio::test]
async fn logout_clears_keyring_and_logged_in_flag() {
    let dir = tempfile::tempdir().unwrap();
    let entry = mock_entry();
    entry
        .set_password(&json!({"oauth_token": {"access_token": "a", "refresh_token": "r", "expires": "2030-01-01T00:00:00Z"}}).to_string())
        .unwrap();
    let yt = YtMusic::with_keyring_entry(dir.path(), entry).unwrap();
    assert!(yt.is_logged_in());
    yt.logout().await;
    assert!(!yt.is_logged_in());
    // Oturum kapalıyken kütüphane Auth hatası verir.
    let e = yt.liked_tracks().await.unwrap_err();
    assert_eq!(e.kind, flowy_plugin_api::ErrorKind::Auth);
    let e = yt.library_playlists().await.unwrap_err();
    assert_eq!(e.kind, flowy_plugin_api::ErrorKind::Auth);
    // Önbellek dosyasında gizli veri yok.
    let f = dir.path().join("rustypipe_cache.json");
    if f.exists() {
        let t = std::fs::read_to_string(f).unwrap();
        assert!(!t.contains("access_token") && !t.contains("refresh_token"));
    }
}

#[tokio::test]
async fn fresh_client_is_logged_out_and_finish_login_needs_begin() {
    let dir = tempfile::tempdir().unwrap();
    let yt = YtMusic::with_keyring_entry(dir.path(), mock_entry()).unwrap();
    assert!(!yt.is_logged_in());
    let e = yt.finish_login().await.unwrap_err();
    assert_eq!(e.kind, flowy_plugin_api::ErrorKind::Auth);
}
