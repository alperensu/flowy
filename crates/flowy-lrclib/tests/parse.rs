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
