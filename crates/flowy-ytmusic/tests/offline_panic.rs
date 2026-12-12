//! Ağ yokken rustypipe'ın `unwrap` panikleri dışarı sızmamalı.
//! `cargo test -p flowy-ytmusic --test offline_panic -- --ignored --nocapture`
//!
//! Tüm istekler ulaşılamaz bir vekil sunucuya (`127.0.0.1:9`) yönlendirilir; ortam
//! değişkeni süreç genelinde olduğu için bu dosyada tek test vardır.

use flowy_plugin_api::{AudioProvider, MetadataProvider, Track};
use flowy_ytmusic::YtMusic;
use flowy_ytmusic::auth::{KEYRING_ACCOUNT, KEYRING_SERVICE};

fn track(id: &str) -> Track {
    Track {
        provider: "ytmusic".into(),
        id: id.into(),
        title: "x".into(),
        artists: vec![],
        album: None,
        duration_ms: None,
        thumbnails: vec![],
        explicit: false,
        view_count: None,
    }
}

#[test]
#[ignore]
fn dead_proxy_yields_errors_not_panics() {
    const DEAD: &str = "http://127.0.0.1:9";
    // SAFETY: çalışma zamanı ve başka iş parçacıkları kurulmadan önce, tek testte.
    unsafe {
        for k in [
            "HTTPS_PROXY",
            "HTTP_PROXY",
            "ALL_PROXY",
            "https_proxy",
            "http_proxy",
        ] {
            std::env::set_var(k, DEAD);
        }
        std::env::remove_var("NO_PROXY");
        std::env::remove_var("no_proxy");
        // yt-dlp yedeği de aynı ölü vekile gider; PATH'te olmasa da sonuç değişmez.
    }
    keyring::set_default_credential_builder(keyring::mock::default_credential_builder());
    let entry = keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let yt = YtMusic::with_keyring_entry(dir.path(), entry).unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let r = yt.resolve_streams(&track("dQw4w9WgXcQ")).await;
        println!("resolve: {r:?}");
        assert!(r.is_err());
        let r = yt.search("sezen aksu").await;
        println!("search: {:?}", r.as_ref().map(|_| ()));
        assert!(r.is_err());
        let r = yt.radio("dQw4w9WgXcQ").await;
        println!("radio: {:?}", r.as_ref().map(|_| ()));
        assert!(r.is_err());
    });
}
