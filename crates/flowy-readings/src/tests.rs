use super::*;
use std::io::Write;

fn roman(lines: &[&str]) -> Vec<String> {
    read(&lines.iter().map(|l| l.to_string()).collect::<Vec<_>>())
}

#[test]
fn japanese_has_words() {
    assert_eq!(
        roman(&[
            "春が来た",
            "私は学校へ行った。",
            "知らないよ、ねえ",
            "見てるのはコーヒー",
            "Hello 世界の果て",
            "「本屋」でマッチを",
            "東京の大きい空を見上げて",
        ]),
        [
            "haru ga kita",
            "watashi wa gakkou e itta.",
            "shiranai yo, nee",
            "miteru no wa koohii",
            "Hello sekai no hate",
            "\"hon'ya\" de matchi o",
            "toukyou no ookii sora o miagete",
        ]
    );
}

#[test]
fn korean_is_written_as_it_is_spoken() {
    for (line, want) in [
        ("한국어", "hangugeo"),
        ("꽃피는 산골", "kkotpineun sangol"),
        ("독립문", "dongnimmun"),
        ("신라", "silla"),
        ("설날", "seollal"),
        ("국물", "gungmul"),
        ("같이", "gachi"),
        ("좋다", "jota"),
        ("좋아", "joa"),
        ("않는", "anneun"),
        ("없어", "eopseo"),
        ("읽어요", "ilgeoyo"),
        ("사랑해, oh", "saranghae, oh"),
        ("왕십리", "wangsimni"),
        ("축하", "chuka"),
        ("있어", "isseo"),
    ] {
        assert_eq!(roman(&[line]), [want], "{line}")
    }
}

#[test]
fn chinese_has_tones_and_is_told_from_japanese() {
    assert_eq!(
        roman(&["春天来了，我们走吧", "OK 你好"]),
        ["chūn tiān lái le, wǒ men zǒu ba", "OK nǐ hǎo"]
    );
    assert_eq!(roman(&["春天", "そら"])[1], "sora");
}

#[test]
fn mixed_lyrics_read_each_line_in_its_own_way() {
    // Korean, Japanese, English and Turkish in one song; the last two have no reading.
    assert_eq!(
        roman(&["사랑해 そら", "空", "Only you", "Gün ışığı", "…"]),
        ["saranghae sora", "sora", "", "", ""]
    );
    // Hanja between Korean words are not read as Chinese.
    assert_eq!(roman(&["사랑 愛"]), ["sarang 愛"]);
}

#[test]
fn composed_and_decomposed_letters_read_the_same() {
    // Hangul as single letters, half-width and voiced kana with a separate mark.
    assert_eq!(roman(&["\u{1112}\u{1161}\u{11ab}"]), ["han"]);
    assert_eq!(roman(&["ｶﾞｯｺｳ", "か\u{3099}"]), ["gakkou", "ga"]);
}

#[test]
fn latin_lyrics_open_no_dictionary() {
    let lines: Vec<String> = [
        "Yağmur çiseliyor, gölgem ıslak",
        "İçimde şarkılar",
        "Été à Paris – “oui”",
        "Привет, мир",
        "",
        "…",
    ]
    .map(String::from)
    .to_vec();
    assert!(!lines.iter().any(|l| has_reading(l)));
    let out = read_with(
        &lines,
        || panic!("Japanese dictionary opened"),
        || panic!("Chinese dictionary opened"),
        || false,
    )
    .unwrap();
    assert!(out.iter().all(String::is_empty));
    for line in ["空", "カ", "나", "ｶ", "\u{1100}"] {
        assert!(has_reading(line), "{line}");
    }
}

#[test]
fn repeated_lines_stop_at_the_song_limit_and_keep_their_rows() {
    let lines = vec!["가".repeat(1_000); SONG_LIMIT / 1_000 + 2];
    let out = read(&lines);
    assert_eq!(out.len(), lines.len());
    assert!(!out[SONG_LIMIT / 1_000 - 1].is_empty());
    assert!(out[SONG_LIMIT / 1_000..].iter().all(String::is_empty));
}

#[test]
fn cancellation_interrupts_a_japanese_line_between_chunks() {
    let dictionary = japanese::Dictionary::open().unwrap();
    let checks = std::cell::Cell::new(0);
    let out = japanese_line(&dictionary, &"あ".repeat(LONGEST * 3), &|| {
        checks.set(checks.get() + 1);
        checks.get() == 2
    });
    assert!(out.is_none());
    assert_eq!(checks.get(), 2);
}

#[test]
fn odd_lines_do_no_harm() {
    for line in [
        "",
        " ",
        "っ",
        "ー",
        "んあ",
        "龘龘龘",
        "𠮷野家で🎵",
        "ッッ!",
        "あ".repeat(900).as_str(),
        "漢字".repeat(400).as_str(),
    ] {
        assert_eq!(roman(&[line, "そら"]).len(), 2);
    }
    // A long line is read to its end.
    let long = roman(&["あ".repeat(900).as_str()]);
    assert_eq!(long[0].matches('a').count(), 900);
}

fn pack(data: &[u8]) -> Vec<u8> {
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    z.write_all(data).unwrap();
    z.finish().unwrap()
}

/// Opens the damaged data and, should it still pass the checks, uses it: never a panic.
fn use_japanese(packed: &[u8]) -> bool {
    let Some(d) = japanese::Dictionary::from_packed(packed) else {
        return false;
    };
    for line in ["春が来た、東京の空", "見てるのはコーヒー 12"] {
        japanese_line(&d, line, &|| false);
    }
    true
}

#[test]
fn damaged_japanese_data_is_rejected_without_a_panic() {
    let packed = include_bytes!("../data/japanese.bin");
    assert!(use_japanese(packed));
    // Damaged file: the checksum or the framing tells.
    for bad in [&[][..], b"flowy", &packed[..packed.len() / 2]] {
        assert!(!use_japanese(bad));
    }
    let mut flipped = packed.to_vec();
    flipped[600_000] ^= 0x55;
    assert!(!use_japanese(&flipped));
    // Well-packed nonsense: the sizes and ranges tell.
    let data = unpack(packed, JAPANESE_MAX).unwrap();
    assert!(!use_japanese(&pack(&data[..data.len() - 1])));
    assert!(!use_japanese(&pack(&vec![0; JAPANESE_MAX + 1])));
    let mut starts = vec![];
    let mut at = 0;
    while at < data.len() {
        let size = u32::from_le_bytes(data[at..at + 4].try_into().unwrap()) as usize;
        starts.push((at, size));
        at += 4 + size;
    }
    assert_eq!(starts.len(), 11);
    for (part, (at, size)) in starts.into_iter().enumerate() {
        // A length that is off by one.
        let mut bad = data.clone();
        bad[at..at + 4].copy_from_slice(&(size as u32 - 1).to_le_bytes());
        assert!(!use_japanese(&pack(&bad)), "size of part {part}");
        // Content of one part replaced: rejected or harmless.
        let mut bad = data.clone();
        bad[at + 4..at + 4 + size].fill(0xff);
        let accepted = use_japanese(&pack(&bad));
        if matches!(part, 2 | 3 | 6 | 10) {
            assert!(!accepted, "content of part {part}");
        }
    }
}

#[test]
fn damaged_chinese_data_is_rejected_without_a_panic() {
    let packed = include_bytes!("../data/chinese.bin");
    let data = unpack(packed, CHINESE_MAX).unwrap();
    assert!(latin::Pinyin::from_packed(packed).is_some());
    let mut wrong_index = data.clone();
    wrong_index[..100].fill(0xff);
    wrong_index[0x5200..0x5200 + 100].fill(0xff);
    for bad in [
        vec![],
        packed[..packed.len() / 2].to_vec(),
        pack(&data[..1000]),
        pack(&wrong_index),
        pack(&vec![b' '; CHINESE_MAX + 1]),
    ] {
        assert!(latin::Pinyin::from_packed(&bad).is_none());
    }
    // Without a dictionary the lines simply have no reading.
    let lines = ["春天".to_string()];
    assert_eq!(read_with(&lines, || None, || None, || false).unwrap(), [""]);
}
