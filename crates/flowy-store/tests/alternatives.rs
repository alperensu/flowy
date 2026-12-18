use flowy_store::{Alternative, ImportMatch, Store};

fn alt(id: &str) -> Alternative {
    Alternative {
        provider: "ytmusic".into(),
        id: id.into(),
        title: "Canlı kayıt".into(),
        kind: "live".into(),
        duration_ms: Some(215_000),
    }
}

#[test]
fn alternative_choice_persists_replaces_and_clears() {
    let s = Store::open_in_memory().unwrap();
    assert_eq!(s.alternative("ytmusic", "orig"), None);
    s.set_alternative("ytmusic", "orig", &alt("v1")).unwrap();
    assert_eq!(s.alternative("ytmusic", "orig"), Some(alt("v1")));
    // A later choice replaces the earlier one; other tracks are untouched.
    s.set_alternative("ytmusic", "orig", &alt("v2")).unwrap();
    s.set_alternative("ytmusic", "other", &alt("v9")).unwrap();
    assert_eq!(s.alternative("ytmusic", "orig").unwrap().id, "v2");
    assert!(s.clear_alternative("ytmusic", "orig").unwrap());
    assert_eq!(s.alternative("ytmusic", "orig"), None);
    assert_eq!(s.alternative("ytmusic", "other").unwrap().id, "v9");
    assert!(!s.clear_alternative("ytmusic", "orig").unwrap());
}

#[test]
fn alternative_choice_survives_reopening_the_database() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("flowy.db");
    {
        let s = Store::open(&path).unwrap();
        s.set_alternative("ytmusic", "orig", &alt("v1")).unwrap();
    }
    // Reopening runs the ensured-table list again: idempotent, data kept.
    let s = Store::open(&path).unwrap();
    assert_eq!(s.alternative("ytmusic", "orig"), Some(alt("v1")));
}

#[test]
fn import_matches_keep_the_latest_record() {
    let s = Store::open_in_memory().unwrap();
    let m = |score: f32| ImportMatch {
        source_title: "Kaynak".into(),
        source_artists: "Sanatçı".into(),
        score,
        duration_gap_ms: Some(1_500),
    };
    assert_eq!(s.import_match("ytmusic", "a"), None);
    s.record_import_matches(&[("ytmusic".into(), "a".into(), m(0.8))])
        .unwrap();
    s.record_import_matches(&[("ytmusic".into(), "a".into(), m(0.95))])
        .unwrap();
    let got = s.import_match("ytmusic", "a").unwrap();
    assert!((got.score - 0.95).abs() < 1e-6);
    assert_eq!(got.duration_gap_ms, Some(1_500));
}

#[test]
fn import_matches_are_capped_and_keep_the_newest() {
    let s = Store::open_in_memory().unwrap();
    let m = |n: usize| ImportMatch {
        source_title: format!("s{n}"),
        source_artists: String::new(),
        score: 0.9,
        duration_gap_ms: None,
    };
    let rows: Vec<_> = (0..flowy_store::MAX_IMPORT_MATCHES + 5)
        .map(|n| ("ytmusic".to_string(), format!("t{n}"), m(n)))
        .collect();
    s.record_import_matches(&rows).unwrap();
    let kept = (0..rows.len())
        .filter(|n| s.import_match("ytmusic", &format!("t{n}")).is_some())
        .count();
    assert_eq!(kept, flowy_store::MAX_IMPORT_MATCHES);
    assert!(
        s.import_match("ytmusic", &format!("t{}", rows.len() - 1))
            .is_some()
    );
}
