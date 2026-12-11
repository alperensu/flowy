use flowy_plugin_api::UrlRewriter;
use flowy_ytmusic::{NodeMemory, failover_url};

const URL: &str = "https://rr1---sn-aaa.googlevideo.com/videoplayback?expire=1790000000&ei=E%3D&mn=sn-aaa%2Csn-bbb&ms=au%2Crdu&sig=A%3D%3D&itag=140";

#[test]
fn failover_swaps_to_second_node_and_keeps_rest_byte_for_byte() {
    let got = failover_url(URL).unwrap();
    assert_eq!(got, URL.replace("rr1---sn-aaa.", "rr1---sn-bbb."));
    assert!(got.starts_with("https://rr1---sn-bbb.googlevideo.com/videoplayback?"));
}

#[test]
fn failover_accepts_plain_comma_list() {
    let u = "https://rr2---sn-x1.googlevideo.com/videoplayback?mn=sn-x1,sn-y2&itag=1";
    assert_eq!(
        failover_url(u).unwrap(),
        "https://rr2---sn-y2.googlevideo.com/videoplayback?mn=sn-x1,sn-y2&itag=1"
    );
}

#[test]
fn failover_none_without_mn_or_second_node() {
    assert_eq!(
        failover_url("https://rr1---sn-aaa.googlevideo.com/videoplayback?itag=1"),
        None
    );
    assert_eq!(
        failover_url("https://rr1---sn-aaa.googlevideo.com/videoplayback?mn=sn-aaa&itag=1"),
        None
    );
    assert_eq!(failover_url("https://example.com/x?mn=a%2Cb"), None);
}

#[test]
fn failover_rejects_hostile_node_names() {
    let u = "https://rr1---sn-aaa.googlevideo.com/v?mn=sn-aaa%2Cevil.com%2Fx";
    assert_eq!(failover_url(u), None);
}

#[test]
fn node_memory_applies_remembered_mapping() {
    let m = NodeMemory::new();
    assert_eq!(m.rewrite(URL), URL);
    m.remember(
        "rr1---sn-aaa.googlevideo.com",
        "rr1---sn-bbb.googlevideo.com",
    );
    assert_eq!(m.rewrite(URL), URL.replace("sn-aaa.", "sn-bbb."));
    assert_eq!(
        m.rewrite("https://rr9---sn-zzz.googlevideo.com/x"),
        "https://rr9---sn-zzz.googlevideo.com/x"
    );
}

#[test]
fn node_memory_works_through_trait() {
    let m: Box<dyn UrlRewriter> = Box::new(NodeMemory::new());
    m.remember(
        "rr1---sn-aaa.googlevideo.com",
        "rr1---sn-bbb.googlevideo.com",
    );
    assert!(m.rewrite(URL).contains("sn-bbb.googlevideo.com"));
    assert!(m.failover(URL).is_some());
}

#[test]
fn node_memory_rejects_foreign_hosts_and_caps_size() {
    let m = NodeMemory::new();
    m.remember("evil.com", "rr1---sn-bbb.googlevideo.com");
    m.remember("rr1---sn-aaa.googlevideo.com", "evil.com");
    assert_eq!(m.rewrite(URL), URL);
    for i in 0..200 {
        m.remember(
            &format!("rr1---sn-n{i}.googlevideo.com"),
            "rr1---sn-bbb.googlevideo.com",
        );
    }
    let hits = (0..200)
        .filter(|i| {
            m.rewrite(&format!("https://rr1---sn-n{i}.googlevideo.com/x"))
                .contains("sn-bbb")
        })
        .count();
    assert!(hits <= 64, "{hits}");
}
