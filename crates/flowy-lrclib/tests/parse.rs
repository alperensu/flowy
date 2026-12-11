use flowy_lrclib::parse_lrc;

#[test]
fn single_tag_converts_to_milliseconds() {
    let l = parse_lrc("[00:12.34] Hello");
    assert_eq!(l.len(), 1);
    assert_eq!(l[0].start_ms, 12_340);
    assert_eq!(l[0].text, "Hello");
}

#[test]
fn multi_tag_line_appears_twice_and_output_is_sorted() {
    let l = parse_lrc("[01:00.00]late\n[00:05.00][00:30.50]chorus\n[00:10.00]mid");
    let got: Vec<(u64, &str)> = l.iter().map(|x| (x.start_ms, x.text.as_str())).collect();
    assert_eq!(
        got,
        vec![
            (5_000, "chorus"),
            (10_000, "mid"),
            (30_500, "chorus"),
            (60_000, "late")
        ]
    );
}

#[test]
fn metadata_and_garbage_lines_are_skipped() {
    let l = parse_lrc("[ar:Someone]\n[ti:Song]\nplain text\n[00:01.00]ok\n[00:xx.00]bad");
    assert_eq!(l.len(), 1);
    assert_eq!(l[0].text, "ok");
}

#[test]
fn fraction_variants() {
    assert_eq!(parse_lrc("[00:01]a")[0].start_ms, 1_000);
    assert_eq!(parse_lrc("[00:01.5]a")[0].start_ms, 1_500);
    assert_eq!(parse_lrc("[00:01.123]a")[0].start_ms, 1_123);
    assert_eq!(parse_lrc("[120:00.00]a")[0].start_ms, 7_200_000);
}

#[test]
fn empty_text_lines_are_kept_as_gaps() {
    let l = parse_lrc("[00:01.00]a\n[00:05.00]\n[00:06.00]b");
    assert_eq!(l.len(), 3);
    assert_eq!(l[1].text, "");
}

#[test]
fn hostile_tag_flood_is_bounded_and_fast() {
    let started = std::time::Instant::now();
    let line = format!("{}{}", "[0:0]".repeat(100_000), "x".repeat(500_000));
    let l = parse_lrc(&line);
    assert!(l.len() <= 64, "stamps per line capped, got {}", l.len());
    assert!(l.iter().all(|x| x.text.chars().count() <= 1_000));
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
}

#[test]
fn total_lines_are_capped() {
    let many: String = (0..20_000)
        .map(|i| format!("[00:{:02}.00]a\n", i % 60))
        .collect();
    let started = std::time::Instant::now();
    let l = parse_lrc(&many);
    assert_eq!(l.len(), 5_000);
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
}

#[test]
fn long_text_is_truncated_on_char_boundary() {
    let l = parse_lrc(&format!("[00:01.00]{}", "ş".repeat(5_000)));
    assert_eq!(l.len(), 1);
    assert_eq!(l[0].text.chars().count(), 1_000);
}
