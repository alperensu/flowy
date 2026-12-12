#![allow(dead_code)]
use flowy_plugin_api::Track;

pub fn track(id: &str) -> Track {
    Track {
        provider: "ytmusic".into(),
        id: id.into(),
        title: format!("Şarkı {id}"),
        artists: vec![],
        album: None,
        duration_ms: Some(1000),
        thumbnails: vec![],
        explicit: false,
        view_count: None,
    }
}
