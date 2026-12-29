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

fn yaml_lines(yaml: &str) -> Vec<flowy_plugin_api::LyricsLine> {
    let body = serde_json::json!({
        "hasWordSync": true, "lyricsfile": yaml,
        "syncedLyrics": "[00:04]Yedek"
    });
    let Some(flowy_plugin_api::Lyrics::Synced(lines)) =
        flowy_lrclib::parse_response(body.to_string().as_bytes()).unwrap()
    else {
        panic!()
    };
    lines
}

#[test]
fn maps_unicode_and_whitespace_and_accepts_overlapping_lines() {
    let lines = yaml_lines(
        r#"
version: 1
metadata: {title: Test, duration_ms: 9000}
lines:
  - text: "İz  東京é 🌱"
    start_ms: 1000
    end_ms: 2400
    words:
      - {text: "İz ", start_ms: 1000}
      - {text: "東京", start_ms: 1300, end_ms: 1650}
      - {text: "é ", start_ms: 1600, end_ms: 1700}
      - {text: "🌱", start_ms: 1900}
  - {text: "Dal", start_ms: 2000, words: [{text: "Dal", start_ms: 2100}]}
plain: "İz  東京é 🌱
Dal"
"#,
    );
    assert_eq!(lines[0].text, "İz  東京é 🌱");
    let ranges: Vec<_> = lines[0]
        .words
        .iter()
        .map(|w| (w.start_char, w.end_char, w.start_ms, w.end_ms))
        .collect();
    assert_eq!(
        ranges,
        [
            (0, 2, 1000, 1300),
            (4, 6, 1300, 1600),
            (6, 8, 1600, 1700),
            (9, 10, 1900, 2400)
        ]
    );
    assert_eq!(lines[1].words[0].end_ms, 2500);
}

#[test]
fn bad_words_keep_their_line_and_do_not_break_the_next_line() {
    let lines = yaml_lines(
        r#"
lines:
  - {text: "a b", start_ms: 1000, words: [{text: "a ", start_ms: 1000}, {text: "b", start_ms: 1099}]}
  - {text: "a b", start_ms: 2000, words: [{text: "a ", start_ms: 2000}, {text: "b", start_ms: 2100}]}
  - {text: "a b c", start_ms: 3000, words: [{text: "a ", start_ms: 3000}, {text: "b ", start_ms: 3029}, {text: "c", start_ms: 3300}]}
  - {text: "a b c", start_ms: 4000, words: [{text: "a ", start_ms: 4000}, {text: "b ", start_ms: 4300}, {text: "c", start_ms: 4200}]}
  - {text: "a b", start_ms: 5000, words: [{text: "a", start_ms: 5000}, {text: "b", start_ms: 5200}]}
  - {text: "a", start_ms: 6000, words: [{text: "a", start_ms: 5999}]}
  - {text: "a", start_ms: 7000, end_ms: 7500, words: [{text: "a", start_ms: 7100, end_ms: 7501}]}
  - {text: "a", start_ms: 8000, words: [{text: "a", start_ms: 8000, end_ms: 7999}]}
  - {text: "a", start_ms: 9000, words: [{text: "a", start_ms: 9000}]}
"#,
    );
    assert_eq!(lines.len(), 9);
    for (i, line) in lines.iter().enumerate() {
        assert_eq!(line.start_ms, (i as u64 + 1) * 1000);
        assert_eq!(!line.words.is_empty(), i == 1 || i == 8);
    }
}

#[test]
fn eleven_words_in_82_ms_are_rejected() {
    let words = (0..11)
        .map(|i| format!(r#"{{text: "a ", start_ms: {}}}"#, 1000 + i * 82 / 10))
        .collect::<Vec<_>>()
        .join(", ");
    let lines = yaml_lines(&format!(
        "lines: [{{text: '{}', start_ms: 1000, words: [{words}]}}]",
        "a ".repeat(11)
    ));
    assert_eq!(lines[0].start_ms, 1000);
    assert!(lines[0].words.is_empty());
}

#[test]
fn malformed_and_excessive_yaml_falls_back_to_lrc() {
    for yaml in [
        "lines: [".to_string(),
        "lines: []".to_string(),
        "lines: [{text: ' ', start_ms: 100}]".to_string(),
        "lines: [&a {text: a, start_ms: 1}, *a]".to_string(),
        format!(
            "metadata: {}0{}
lines: [{{text: a, start_ms: 1}}]",
            "[".repeat(15),
            "]".repeat(15)
        ),
        format!("lines: [{{text: {}, start_ms: 1}}]", "a".repeat(1001)),
        format!(
            "lines:
{}",
            "  - {text: a, start_ms: 1}
"
            .repeat(5001)
        ),
        format!(
            "lines:
{}",
            format!(
                "  - {{text: {}, start_ms: 1}}
",
                "a".repeat(1000)
            )
            .repeat(201)
        ),
    ] {
        assert_eq!(yaml_lines(&yaml)[0].text, "Yedek");
    }
}

#[test]
fn invalid_optional_fields_do_not_hide_plain_lyrics() {
    for body in [
        r#"{"hasWordSync":true,"lyricsfile":"[","plainLyrics":"Yedek"}"#,
        r#"{"hasWordSync":true,"lyricsfile":{},"plainLyrics":"Yedek"}"#,
        r#"{"hasWordSync":false,"lyricsfile":"lines: [{text: a, start_ms: 1}]","plainLyrics":"Yedek"}"#,
    ] {
        assert_eq!(
            flowy_lrclib::parse_response(body.as_bytes()).unwrap(),
            Some(flowy_plugin_api::Lyrics::Plain("Yedek".into()))
        );
    }
}

#[test]
fn word_limits_are_local_then_document_wide() {
    let words = (0..257)
        .map(|i| format!(r#"{{text: "a", start_ms: {}}}"#, i * 100))
        .collect::<Vec<_>>()
        .join(", ");
    let row = format!(
        r#"  - {{text: "{}", start_ms: 0, words: [{words}]}}
"#,
        "a".repeat(257)
    );
    let lines = yaml_lines(&format!(
        "lines:
{row}"
    ));
    assert_eq!(lines[0].text.len(), 257);
    assert!(lines[0].words.is_empty());
    assert_eq!(
        yaml_lines(&format!(
            "lines:
{}",
            row.repeat(39)
        ))[0]
            .text,
        "Yedek"
    );
}
