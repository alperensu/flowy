//! A loopback stream (the LAN gateway) must never go through a proxy, whatever the
//! environment says. This file holds a single test because it sets process environment.

mod common;

use std::io::Read;
use std::sync::Arc;

use common::{Behavior, pattern, serve, stream};
use flowy_audio::range_reader::{RangeReader, default_client};
use flowy_plugin_api::NoRewrite;

#[test]
fn loopback_streams_ignore_proxy_environment() {
    // A proxy that nothing listens on: any request that tried it would fail.
    // SAFETY: the only test in this binary; no other thread reads the environment yet.
    unsafe {
        for k in ["HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"] {
            std::env::set_var(k, "http://127.0.0.1:9");
        }
        for k in ["NO_PROXY", "no_proxy"] {
            std::env::remove_var(k);
        }
    }
    let body = pattern(200_000);
    let srv = serve(body.clone(), Behavior::Normal);
    // `default_client` was built after the variables were set: it would use the proxy.
    let mut r = RangeReader::new(
        default_client(),
        stream(srv.url("/a.mp3"), Some(body.len() as u64)),
        Arc::new(NoRewrite),
    )
    .unwrap();
    let mut got = Vec::new();
    r.read_to_end(&mut got).unwrap();
    assert!(got == body);
}
