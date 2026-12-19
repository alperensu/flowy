//! YouTube akış çözümü başka sağlayıcının kimliğini (ör. yerel kitaplık UUID'si) asla almaz.
//! Denetim ağdan önce yapılır; bu testte ağ isteği yoktur.

use flowy_plugin_api::{AudioProvider, ErrorKind, Track};
use flowy_ytmusic::YtMusic;
use flowy_ytmusic::auth::{KEYRING_ACCOUNT, KEYRING_SERVICE};

#[test]
fn non_youtube_track_is_rejected_before_any_request() {
    keyring::set_default_credential_builder(keyring::mock::default_credential_builder());
    let entry = keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let yt = YtMusic::with_keyring_entry(dir.path(), entry).unwrap();
    let local = Track {
        provider: "local".into(),
        id: "0b8c3e8e-6f7a-4f55-a1a5-8c3d2f4f9a10".into(),
        title: "x".into(),
        artists: vec![],
        album: None,
        duration_ms: None,
        thumbnails: vec![],
        explicit: false,
        view_count: None,
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let err = rt
        .block_on(yt.resolve_streams(&local))
        .expect_err("a local track must not resolve through YouTube");
    assert_eq!(err.kind, ErrorKind::NotFound);
}
