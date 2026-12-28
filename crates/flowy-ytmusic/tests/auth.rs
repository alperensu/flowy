//! Oturum depolama testleri (çevrimdışı; sahte keyring arka ucu).

use flowy_ytmusic::auth::{
    CommitGate, KEYRING_ACCOUNT, KEYRING_SERVICE, validate_verification_url,
};
use flowy_ytmusic::{AccountCaps, KeyringStorage, YtMusic, filter_cookies};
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
fn instance_that_never_held_secrets_does_not_delete_keyring_entry() {
    let dir = tempfile::tempdir().unwrap();
    let e = mock_entry();
    e.set_password(
        &json!({"oauth_token": {"access_token": "a", "refresh_token": "r"}}).to_string(),
    )
    .unwrap();
    let st = KeyringStorage::new(dir.path().join("c.json"), e);
    // Hiç okuma yapılmadı (anahtar deposu geçici okunamamış gibi): silme yok.
    st.write(&json!({"clients": {}}).to_string());
    let merged: Value = serde_json::from_str(&st.read().unwrap()).unwrap();
    assert!(merged.get("oauth_token").is_some());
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
        "https://www.youtube.com/device",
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
        "https://accounts.google.com/o/oauth2/device/usercode",
        "https://sites.google.com/device",
        "https://www.google.com/url?q=https://evil.com",
        "https://www.google.com/device?x=1",
        "https://www.google.com/other",
        "javascript:alert(1)",
        "file:///c:/windows",
        "",
    ] {
        assert!(validate_verification_url(bad).is_err(), "{bad}");
    }
}

#[tokio::test]
async fn logout_clears_session_and_caps() {
    let dir = tempfile::tempdir().unwrap();
    let entry = mock_entry();
    entry
        .set_password(&json!({"oauth_token": {"access_token": "a", "refresh_token": "r", "expires": "2030-01-01T00:00:00Z"}}).to_string())
        .unwrap();
    let yt = YtMusic::with_keyring_entry(dir.path(), entry).unwrap();
    assert!(yt.is_logged_in());
    assert_eq!(
        yt.capabilities(),
        AccountCaps {
            authenticated_playback: true,
            library: false
        }
    );
    yt.logout().await.unwrap();
    assert!(!yt.is_logged_in());
    assert_eq!(yt.capabilities(), AccountCaps::default());
    // Çerez yokken kütüphane Auth hatası verir.
    for e in [
        yt.liked_tracks().await.unwrap_err(),
        yt.library_playlists().await.unwrap_err(),
        yt.personal_home().await.unwrap_err(),
    ] {
        assert_eq!(e.kind, flowy_plugin_api::ErrorKind::Auth);
    }
    let f = dir.path().join("rustypipe_cache.json");
    if f.exists() {
        let t = std::fs::read_to_string(f).unwrap();
        assert!(!t.contains("access_token") && !t.contains("refresh_token"));
    }
}

#[tokio::test]
async fn cookie_session_gives_library_cap_only() {
    let dir = tempfile::tempdir().unwrap();
    let entry = mock_entry();
    entry
        .set_password(&json!({"auth_cookie": {"cookie": "SAPISID=x"}}).to_string())
        .unwrap();
    let yt = YtMusic::with_keyring_entry(dir.path(), entry).unwrap();
    assert_eq!(
        yt.capabilities(),
        AccountCaps {
            authenticated_playback: false,
            library: true
        }
    );
    assert!(yt.is_logged_in());
}

#[tokio::test]
async fn fresh_client_is_logged_out_and_finish_login_needs_begin() {
    let dir = tempfile::tempdir().unwrap();
    let yt = YtMusic::with_keyring_entry(dir.path(), mock_entry()).unwrap();
    assert!(!yt.is_logged_in());
    let e = yt.finish_login().await.unwrap_err();
    assert_eq!(e.kind, flowy_plugin_api::ErrorKind::Auth);
}

#[test]
fn only_allowlisted_fields_reach_disk() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("c.json");
    let st = KeyringStorage::new(&file, mock_entry());
    st.write(
        &json!({
            "clients": {}, "deobf": {"x": 1},
            "po_token_session": "SECRET_PO", "future_secret": {"token": "SECRET_F"},
            "oauth_token": {"access_token": "a", "refresh_token": "r"},
        })
        .to_string(),
    );
    let t = std::fs::read_to_string(&file).unwrap();
    let v: Value = serde_json::from_str(&t).unwrap();
    let mut keys: Vec<_> = v.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(keys, ["clients", "deobf"]);
    assert!(!t.contains("SECRET"));
}

#[test]
fn legacy_plaintext_secrets_are_dropped_from_file() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("c.json");
    std::fs::write(&file, sample_cache()).unwrap();
    let st = KeyringStorage::new(&file, mock_entry());
    let merged: Value = serde_json::from_str(&st.read().unwrap()).unwrap();
    // Taşınmaz: dosyadaki gizli alan yok sayılır ve dosyadan silinir.
    assert!(merged.get("oauth_token").is_none());
    let on_disk = std::fs::read_to_string(&file).unwrap();
    assert!(!on_disk.contains("access_token") && !on_disk.contains("refresh_token"));
}

#[test]
fn large_cookie_secret_roundtrips_through_chunks() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("c.json");
    let st = KeyringStorage::new(&file, mock_entry());
    let big = "A".repeat(6000);
    st.write(&json!({"clients": {}, "auth_cookie": {"cookie": big}}).to_string());
    let merged: Value = serde_json::from_str(&st.read().unwrap()).unwrap();
    assert_eq!(
        merged["auth_cookie"]["cookie"].as_str().unwrap().len(),
        6000
    );
    assert!(!std::fs::read_to_string(&file).unwrap().contains("AAAA"));
}

#[test]
fn revoked_token_write_clears_keyring() {
    let dir = tempfile::tempdir().unwrap();
    let st = KeyringStorage::new(dir.path().join("c.json"), mock_entry());
    st.write(&sample_cache());
    assert!(st.read().unwrap().contains("refresh_token"));
    // Bu örnek gizli veri yazdı; sonra belirteçsiz önbellek yazarsa kayıt silinir.
    st.write(&json!({"clients": {}}).to_string());
    let merged: Value = serde_json::from_str(&st.read().unwrap_or("{}".into())).unwrap();
    assert!(merged.get("oauth_token").is_none());
}

#[test]
fn cookie_filter_keeps_only_needed_youtube_google_cookies() {
    let txt = "# Netscape HTTP Cookie File
.youtube.com	TRUE	/	TRUE	0	SAPISID	sap123
#HttpOnly_.youtube.com	TRUE	/	TRUE	0	__Secure-3PSID	psid
.google.com	TRUE	/	TRUE	0	SID	sid1
.evil.com	TRUE	/	TRUE	0	SID	stolen
.youtube.com	TRUE	/	TRUE	0	_ga	tracking
.youtube.com	TRUE	/	TRUE	0	SID	dup
";
    let h = filter_cookies(txt).unwrap();
    assert_eq!(h, "SAPISID=sap123; __Secure-3PSID=psid; SID=dup");
    assert!(!h.contains("stolen") && !h.contains("tracking") && !h.contains("sid1"));

    let raw = "Cookie: SAPISID=abc; _ga=1; SID=s; HSID=h; random=zzz";
    assert_eq!(filter_cookies(raw).unwrap(), "SAPISID=abc; SID=s; HSID=h");

    // SAPISID olmadan reddedilir; hata metni değer içermez.
    let e = filter_cookies("SID=secretvalue").unwrap_err();
    assert!(!e.message.contains("secretvalue"));
    assert!(filter_cookies("").is_err());
}

#[test]
fn cookie_import_never_keeps_google_com_master_cookies() {
    let txt = ".google.com\tTRUE\t/\tTRUE\t0\tSID\tgoogle_master\n\
.google.com\tTRUE\t/\tTRUE\t0\t__Secure-1PSID\tgoogle_master2\n\
accounts.google.com\tFALSE\t/\tTRUE\t0\tHSID\tgoogle_master3\n\
.youtube.com\tTRUE\t/\tTRUE\t0\tSAPISID\tyt1\n\
music.youtube.com\tFALSE\t/\tTRUE\t0\tSID\tyt_sid\n";
    let h = filter_cookies(txt).unwrap();
    assert_eq!(h, "SAPISID=yt1; SID=yt_sid");
    assert!(!h.contains("google_master"));
    // Yalnızca google.com çerezleri varsa reddedilir.
    assert!(filter_cookies(".google.com\tTRUE\t/\tTRUE\t0\tSAPISID\tg\n").is_err());
}

#[tokio::test]
async fn import_cookie_rejects_unusable_input_before_any_network_or_storage() {
    let dir = tempfile::tempdir().unwrap();
    let yt = YtMusic::with_keyring_entry(dir.path(), mock_entry()).unwrap();
    for bad in [
        "",
        "SID=only",
        ".google.com\tTRUE\t/\tTRUE\t0\tSAPISID\tg\n",
    ] {
        let e = yt
            .import_cookie(bad, &CommitGate::default())
            .await
            .unwrap_err();
        assert_eq!(e.kind, flowy_plugin_api::ErrorKind::Auth);
    }
    assert_eq!(yt.capabilities(), AccountCaps::default());
}

#[test]
fn deobf_retry_lock_is_never_persisted() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("c.json");
    // Eski sürümün yazdığı kilit: başlangıçta okunurken atılır ve dosyadan da silinir.
    std::fs::write(
        &file,
        json!({"deobf": {
            "last_update": "2026-01-01T00:00:00Z",
            "retry_at": "2099-01-01T00:00:00Z",
            "failed_version": "0.11.4",
            "data": {"sts": "1"}
        }})
        .to_string(),
    )
    .unwrap();
    let st = KeyringStorage::new(&file, mock_entry());
    let merged: Value = serde_json::from_str(&st.read().unwrap()).unwrap();
    assert!(merged["deobf"].get("retry_at").is_none());
    assert!(merged["deobf"].get("failed_version").is_none());
    assert_eq!(merged["deobf"]["data"]["sts"], "1");
    let on_disk = std::fs::read_to_string(&file).unwrap();
    assert!(!on_disk.contains("retry_at") && !on_disk.contains("failed_version"));
    // Yazımda da diske gitmez.
    st.write(
        &json!({"deobf": {"retry_at": "2099-01-01T00:00:00Z", "failed_version": "x"}}).to_string(),
    );
    let on_disk = std::fs::read_to_string(&file).unwrap();
    assert!(!on_disk.contains("retry_at") && !on_disk.contains("failed_version"));
}
