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
    assert_eq!(m.entry_counts(), (0, 0));
    let url = |i: u32| {
        format!("https://rr1---sn-n{i}.googlevideo.com/videoplayback?mn=sn-n{i}%2Csn-bbb&itag=140")
    };
    for i in 0..200 {
        m.remember(
            &format!("rr1---sn-n{i}.googlevideo.com"),
            "rr1---sn-bbb.googlevideo.com",
        );
        let (map, dead) = m.entry_counts();
        assert!(map <= 64 && dead <= 64, "{map} {dead}");
    }
    // The newest mapping is applied (positive case), older ones were evicted by the cap.
    assert!(m.rewrite(&url(199)).contains("rr1---sn-bbb."));
    let hits = (0..200)
        .filter(|i| m.rewrite(&url(*i)).contains("rr1---sn-bbb."))
        .count();
    assert!((1..=64).contains(&hits), "{hits}");
}

#[test]
fn failover_alternates_back_to_the_primary_node() {
    let alt = failover_url(URL).unwrap();
    assert!(alt.contains("rr1---sn-bbb."));
    // The fallback failed too: the next failover retries the original (recovered) node.
    assert_eq!(failover_url(&alt).unwrap(), URL);
}

#[test]
fn node_memory_forgets_after_ttl_and_when_the_node_answers_again() {
    let m = NodeMemory::new();
    let t0 = std::time::Instant::now();
    m.remember_at(
        "rr1---sn-aaa.googlevideo.com",
        "rr1---sn-bbb.googlevideo.com",
        t0,
    );
    let rr3 = URL.replace("rr1---sn-aaa.", "rr3---sn-aaa.");
    assert!(m.rewrite_at(&rr3, t0).contains("rr3---sn-bbb."));
    // After the TTL the primary node is tried again.
    let later = t0 + flowy_ytmusic::nodes::NODE_TTL;
    assert_eq!(m.rewrite_at(URL, later), URL);
    assert_eq!(m.rewrite_at(&rr3, later), rr3);
    // A successful failover back to sn-aaa clears its dead mark and the old mapping.
    m.remember_at(
        "rr1---sn-aaa.googlevideo.com",
        "rr1---sn-bbb.googlevideo.com",
        t0,
    );
    m.remember_at(
        "rr1---sn-bbb.googlevideo.com",
        "rr1---sn-aaa.googlevideo.com",
        t0,
    );
    assert_eq!(m.rewrite_at(&rr3, t0), rr3);
    assert_eq!(m.rewrite_at(URL, t0), URL);
}

#[test]
fn rewrites_never_leave_googlevideo_https() {
    let m = NodeMemory::new();
    m.remember(
        "rr1---sn-aaa.googlevideo.com",
        "rr1---sn-bbb.googlevideo.com",
    );
    for u in [
        // Userinfo trick: the raw host split differs from the parsed host.
        "https://x@rr1---sn-aaa.googlevideo.com/v?mn=sn-aaa%2Csn-bbb",
        "http://rr1---sn-aaa.googlevideo.com/v?mn=sn-aaa%2Csn-bbb",
        "https://rr1---sn-aaa.googlevideo.com.evil.com/v?mn=sn-aaa%2Csn-bbb",
    ] {
        assert_eq!(failover_url(u), None, "{u}");
        assert_eq!(m.rewrite(u), u, "{u}");
    }
}

/// Regression: a host outside the URL's own `mn=` list (e.g. a redirect target learned from
/// another track) must not be swapped in; googlevideo answers such a URL with HTTP 400.
#[test]
fn node_memory_ignores_mapping_to_node_outside_mn_list() {
    let m = NodeMemory::new();
    m.remember(
        "rr1---sn-aaa.googlevideo.com",
        "rr4---sn-u14g55-cb.googlevideo.com",
    );
    // Never the unlisted host; at most the URL's own `mn=` failover node.
    let got = m.rewrite(URL);
    assert!(!got.contains("sn-u14g55-cb"), "{got}");
    assert!(
        got == URL || Some(got.clone()) == failover_url(URL),
        "{got}"
    );
    // A listed node is still applied.
    m.remember(
        "rr1---sn-aaa.googlevideo.com",
        "rr1---sn-bbb.googlevideo.com",
    );
    assert_eq!(m.rewrite(URL), URL.replace("sn-aaa.", "sn-bbb."));
}

/// Bir düğüm (`sn-aaa`) ulaşılamaz bulununca aynı düğümün diğer `rrN` ana makineleri de
/// bağlantı zaman aşımı beklemeden kendi `mn=` yedeklerine yazılır.
#[test]
fn node_memory_applies_dead_node_to_other_rr_hosts() {
    let m = NodeMemory::new();
    m.remember(
        "rr1---sn-aaa.googlevideo.com",
        "rr1---sn-bbb.googlevideo.com",
    );
    let rr3 = URL.replace("rr1---sn-aaa.", "rr3---sn-aaa.");
    assert_eq!(
        m.rewrite(&rr3),
        rr3.replace("rr3---sn-aaa.", "rr3---sn-bbb.")
    );
    // A URL without an `mn` list is left alone.
    let bare = "https://rr3---sn-aaa.googlevideo.com/videoplayback?itag=140";
    assert_eq!(m.rewrite(bare), bare);
    m.clear();
    assert_eq!(m.rewrite(&rr3), rr3);
}
