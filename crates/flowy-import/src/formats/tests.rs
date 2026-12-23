//! File-level tests with synthetic data only: every format, encodings, size limits,
//! malformed input, entity attacks. (Format-internal cases live next to each reader.)

use std::io::Write;
use std::sync::atomic::AtomicBool;

use super::*;

fn no_cancel() -> AtomicBool {
    AtomicBool::new(false)
}

fn write_tmp(dir: &tempfile::TempDir, name: &str, bytes: &[u8]) -> std::path::PathBuf {
    let p = dir.path().join(name);
    std::fs::File::create(&p).unwrap().write_all(bytes).unwrap();
    p
}

fn utf16le(s: &str, bom: bool) -> Vec<u8> {
    let mut v = if bom { vec![0xFF, 0xFE] } else { vec![] };
    for u in s.encode_utf16() {
        v.extend(u.to_le_bytes());
    }
    v
}

const ID: &str = "4uLU6hMCjMI75M1A2tKUQC";

fn exportify() -> String {
    format!(
        "Track URI,Track Name,Album Name,Artist Name(s),Release Date,Duration (ms)\n\
         spotify:track:{ID},Test Song,Test Album,Band One;Band Two,2020-01-01,201000\n\
         spotify:track:{ID},\"Quoted, Title\",,Solo,2021-02-02,180500\n"
    )
}

fn library_xml() -> String {
    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
     <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
     <plist version=\"1.0\"><dict><key>Tracks</key><dict>\
     <key>1</key><dict><key>Track ID</key><integer>1</integer><key>Name</key><string>Eins</string><key>Artist</key><string>A</string><key>Total Time</key><integer>100000</integer></dict>\
     <key>2</key><dict><key>Track ID</key><integer>2</integer><key>Name</key><string>Zwei</string><key>Artist</key><string>B</string></dict>\
     </dict><key>Playlists</key><array>\
     <dict><key>Name</key><string>Eine</string><key>Playlist Items</key><array><dict><key>Track ID</key><integer>1</integer></dict></array></dict>\
     <dict><key>Name</key><string>Andere</string><key>Playlist Items</key><array><dict><key>Track ID</key><integer>2</integer></dict><dict><key>Track ID</key><integer>1</integer></dict></array></dict>\
     </array></dict></plist>"
        .to_owned()
}

#[test]
fn csv_file_with_every_encoding() {
    let dir = tempfile::tempdir().unwrap();
    let c = no_cancel();
    for (name, bytes) in [
        ("plain.csv", exportify().into_bytes()),
        (
            "bom.csv",
            [&[0xEF, 0xBB, 0xBF][..], exportify().as_bytes()].concat(),
        ),
        ("u16.csv", utf16le(&exportify(), true)),
        ("crlf.csv", exportify().replace('\n', "\r\n").into_bytes()),
    ] {
        let p = write_tmp(&dir, name, &bytes);
        let r = read_playlist_file(&p, &c).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        assert_eq!(r.kind, SourceKind::ExportifyCsv, "{name}");
        assert_eq!(r.lists.len(), 1);
        let t = &r.lists[0].tracks;
        assert_eq!(t.len(), 2, "{name}");
        assert_eq!(t[0].artists, ["Band One", "Band Two"]);
        assert_eq!(t[1].title, "Quoted, Title");
        assert_eq!(t[1].duration_ms, Some(180_500));
        assert_eq!(r.lists[0].name, name.trim_end_matches(".csv"));
    }
}

#[test]
fn apple_music_text_export_utf16_tab_separated() {
    let dir = tempfile::tempdir().unwrap();
    let txt = "Name\tArtist\tComposer\tAlbum\tTime\r\nŞarkı Bir\tSanatçı\t\tAlbüm\t3:30\r\nTwo\tOther\t\t\t4:00\r\n";
    let p = write_tmp(&dir, "Playlist.txt", &utf16le(txt, true));
    let r = read_playlist_file(&p, &no_cancel()).unwrap();
    assert_eq!(r.kind, SourceKind::CsvFile);
    let t = &r.lists[0].tracks;
    assert_eq!(t[0].title, "Şarkı Bir");
    assert_eq!(t[0].duration_ms, Some(210_000));
    assert_eq!(t[1].duration_ms, Some(240_000));
}

#[test]
fn library_xml_lists_to_choose_from() {
    let dir = tempfile::tempdir().unwrap();
    for (name, bytes) in [
        ("Library.xml", library_xml().into_bytes()),
        (
            "bom.xml",
            [&[0xEF, 0xBB, 0xBF][..], library_xml().as_bytes()].concat(),
        ),
        ("u16.xml", utf16le(&library_xml(), true)),
        ("noext", library_xml().into_bytes()),
    ] {
        let p = write_tmp(&dir, name, &bytes);
        let r = read_playlist_file(&p, &no_cancel()).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        assert_eq!(r.kind, SourceKind::AppleLibrary, "{name}");
        assert_eq!(r.lists.len(), 2, "{name}");
        assert_eq!(r.lists[0].name, "Eine");
        assert_eq!(r.lists[1].tracks.len(), 2);
        assert_eq!(r.lists[1].tracks[1].duration_ms, Some(100_000));
    }
}

#[test]
fn entity_attacks_are_rejected_from_files() {
    let dir = tempfile::tempdir().unwrap();
    let lol = "<?xml version=\"1.0\"?><!DOCTYPE plist [<!ENTITY a \"aaaaaaaaaa\">\
        <!ENTITY b \"&a;&a;&a;&a;&a;&a;&a;&a;&a;&a;\"><!ENTITY c \"&b;&b;&b;&b;&b;&b;&b;&b;&b;&b;\">]>\
        <plist><dict><key>Tracks</key><dict><key>1</key><dict><key>Name</key><string>&c;</string></dict></dict></dict></plist>";
    let p = write_tmp(&dir, "bomb.xml", lol.as_bytes());
    assert_eq!(
        read_playlist_file(&p, &no_cancel()),
        Err(FileError::XmlForbidden)
    );
    let xxe = "<?xml version=\"1.0\"?><!DOCTYPE plist [<!ENTITY x SYSTEM \"file:///C:/Windows/win.ini\">]>\
        <plist><dict><key>Tracks</key><dict><key>1</key><dict><key>Name</key><string>&x;</string></dict></dict></dict></plist>";
    let p = write_tmp(&dir, "xxe.xml", xxe.as_bytes());
    assert_eq!(
        read_playlist_file(&p, &no_cancel()),
        Err(FileError::XmlForbidden)
    );
    // Same attack as pasted text.
    assert_eq!(
        read_playlist_text(xxe, &no_cancel()),
        Err(FileError::XmlForbidden)
    );
}

#[test]
fn m3u_and_plain_text_files() {
    let dir = tempfile::tempdir().unwrap();
    let m3u =
        "#EXTM3U\n#EXTINF:215,Tarkan - Şımarık\nC:\\Music\\a.mp3\n#EXTINF:100,B - C\n/x/b.mp3\n";
    for name in ["l.m3u", "l.m3u8", "l"] {
        let p = write_tmp(&dir, name, m3u.as_bytes());
        let r = read_playlist_file(&p, &no_cancel()).unwrap();
        assert_eq!(r.kind, SourceKind::M3u, "{name}");
        assert_eq!(r.lists[0].tracks.len(), 2);
        assert_eq!(r.lists[0].tracks[0].duration_ms, Some(215_000));
    }
    // Windows-1254 .m3u
    let cp = [
        &b"#EXTINF:10,"[..],
        &[0xDD, 0x73, 0x6D, 0x65, 0x74],
        b" - Ba\xFE\n/x.mp3\n",
    ]
    .concat();
    let p = write_tmp(&dir, "cp.m3u", &cp);
    let r = read_playlist_file(&p, &no_cancel()).unwrap();
    assert_eq!(r.lists[0].tracks[0].artists, ["İsmet"]);
    assert_eq!(r.lists[0].tracks[0].title, "Başş".replace("şş", "ş"));
    let txt = "1. Daft Punk - One More Time\nSezen Aksu - Gollum\n\nDaft Punk - One More Time\nsadece bir ad\n";
    let p = write_tmp(&dir, "liste.txt", txt.as_bytes());
    let r = read_playlist_file(&p, &no_cancel()).unwrap();
    assert_eq!(r.kind, SourceKind::PlainText);
    assert_eq!(r.lists[0].tracks.len(), 3);
    assert!(r.warnings.contains(&FileWarning::DuplicatesMerged(1)));
    assert_eq!(r.lists[0].name, "liste");
}

#[test]
fn pasted_text_accepts_lists_and_tables() {
    let r = read_playlist_text("A - B\nC - D", &no_cancel()).unwrap();
    assert_eq!(
        (r.kind, r.lists[0].tracks.len()),
        (SourceKind::PlainText, 2)
    );
    let r = read_playlist_text(&exportify(), &no_cancel()).unwrap();
    assert_eq!(r.kind, SourceKind::ExportifyCsv);
    assert_eq!(
        read_playlist_text("   \n ", &no_cancel()),
        Err(FileError::Empty)
    );
    assert_eq!(
        read_playlist_text(&"x".repeat(MAX_PASTED_BYTES + 1), &no_cancel()),
        Err(FileError::TooLarge(MAX_PASTED_BYTES as u64))
    );
}

#[test]
fn oversize_files_are_refused_without_reading_them_whole() {
    let dir = tempfile::tempdir().unwrap();
    let lim = FormatLimits {
        max_text_bytes: 1000,
        max_xml_bytes: 2000,
        ..FormatLimits::default()
    };
    let big = "A - B\n".repeat(400);
    let p = write_tmp(&dir, "big.txt", big.as_bytes());
    assert_eq!(
        read_playlist_file_with(&p, &no_cancel(), &lim),
        Err(FileError::TooLarge(1000))
    );
    let mut xml = library_xml();
    xml.push_str(&" ".repeat(3000));
    let p = write_tmp(&dir, "big.xml", xml.as_bytes());
    assert_eq!(
        read_playlist_file_with(&p, &no_cancel(), &lim),
        Err(FileError::TooLarge(2000))
    );
}

#[test]
fn xml_stream_is_capped_even_when_metadata_lies() {
    // A reader that yields endless data must stop at the limit (Take), not run for ever.
    let lim = FormatLimits {
        max_xml_bytes: 5000,
        ..FormatLimits::default()
    };
    let endless = std::io::repeat(b'<').take(lim.max_xml_bytes + 1);
    let r = plist::read(std::io::BufReader::new(endless), &lim, &no_cancel());
    assert!(r.is_err());
}

#[test]
fn many_playlists_are_limited() {
    let mut xml = String::from(
        "<?xml version=\"1.0\"?><plist><dict><key>Tracks</key><dict>\
         <key>1</key><dict><key>Track ID</key><integer>1</integer><key>Name</key><string>S</string></dict>\
         </dict><key>Playlists</key><array>",
    );
    for i in 0..30 {
        xml.push_str(&format!(
            "<dict><key>Name</key><string>L{i}</string><key>Playlist Items</key><array>\
             <dict><key>Track ID</key><integer>1</integer></dict></array></dict>"
        ));
    }
    xml.push_str("</array></dict></plist>");
    let lim = FormatLimits {
        max_playlists: 10,
        ..FormatLimits::default()
    };
    let r = read_playlist_bytes(xml.as_bytes(), "", "xml", &no_cancel(), &lim).unwrap();
    assert_eq!(r.lists.len(), 10);
    assert!(r.warnings.contains(&FileWarning::ListsDropped(20)));
}

#[test]
fn unrecognised_binary_empty_and_missing() {
    let dir = tempfile::tempdir().unwrap();
    let c = no_cancel();
    let p = write_tmp(
        &dir,
        "x.bin",
        &[0, 1, 2, 3, 4, 0xFF, 0, 0, 7, 7, 7, 7, 0, 0],
    );
    assert_eq!(read_playlist_file(&p, &c), Err(FileError::Binary));
    let p = write_tmp(&dir, "x.zip", b"PK\x03\x04abcdefghijkl");
    assert!(read_playlist_file(&p, &c).is_err());
    let p = write_tmp(&dir, "e.txt", b"");
    assert_eq!(read_playlist_file(&p, &c), Err(FileError::Empty));
    assert_eq!(
        read_playlist_file(&dir.path().join("none.csv"), &c),
        Err(FileError::Unreadable)
    );
    assert_eq!(
        read_playlist_file(dir.path(), &c),
        Err(FileError::Unreadable)
    );
    let p = write_tmp(&dir, "h.html", b"<html><body>hello</body></html>");
    assert_eq!(read_playlist_file(&p, &c), Err(FileError::Unrecognized));
    let p = write_tmp(&dir, "j.json", b"{\"a\": 1}");
    assert_eq!(read_playlist_file(&p, &c), Err(FileError::Unrecognized));
    let p = write_tmp(&dir, "t.csv", b"a,b\n1,2\n");
    assert_eq!(read_playlist_file(&p, &c), Err(FileError::Unrecognized));
    let p = write_tmp(&dir, "ok.txt", b"A - B\n");
    assert_eq!(
        read_playlist_file(&p, &AtomicBool::new(true)),
        Err(FileError::Cancelled)
    );
}

#[test]
fn truncated_prefixes_and_garbage_never_panic() {
    let samples: Vec<Vec<u8>> = vec![
        exportify().into_bytes(),
        library_xml().into_bytes(),
        utf16le(&library_xml(), true),
        utf16le(&exportify(), true),
        b"#EXTM3U\n#EXTINF:1,A - B\nx.mp3\n".to_vec(),
        "A - B\nC - D\n".as_bytes().to_vec(),
    ];
    let c = no_cancel();
    let lim = FormatLimits::default();
    for s in &samples {
        for n in 0..s.len().min(600) {
            let _ = read_playlist_bytes(&s[..n], "x", "", &c, &lim);
            let _ = read_playlist_bytes(&s[..n], "x", "csv", &c, &lim);
            let _ = read_playlist_bytes(&s[..n], "x", "m3u", &c, &lim);
        }
    }
    // Deterministic pseudo-random bytes.
    let mut x: u32 = 0x1234_5678;
    for _ in 0..200 {
        let len = {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (x >> 20) as usize % 300
        };
        let buf: Vec<u8> = (0..len)
            .map(|_| {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (x >> 24) as u8
            })
            .collect();
        let _ = read_playlist_bytes(&buf, "g", "", &c, &lim);
    }
}

#[test]
fn list_over_the_track_limit_keeps_the_first_songs() {
    let lim = FormatLimits {
        max_list_tracks: 5,
        ..FormatLimits::default()
    };
    let text: String = (0..20)
        .map(|i| format!("Artist {i} - Song {i}\n"))
        .collect();
    let r = read_playlist_bytes(text.as_bytes(), "l", "txt", &no_cancel(), &lim).unwrap();
    assert_eq!(r.lists[0].tracks.len(), 5);
    assert!(matches!(
        r.warnings[0],
        FileWarning::ListTruncated { total: 20, .. }
    ));
}

#[test]
fn bomless_utf16_text_and_xml_reach_the_right_reader() {
    let dir = tempfile::tempdir().unwrap();
    // Text with characters whose low byte is zero ("Ā").
    let p = write_tmp(&dir, "l.txt", &utf16le("Ā - Song\nBand - Other\n", false));
    let r = read_playlist_file(&p, &no_cancel()).unwrap();
    assert_eq!(r.kind, SourceKind::PlainText);
    assert_eq!(r.lists[0].tracks.len(), 2);
    assert_eq!(r.lists[0].tracks[0].artists, ["Ā"]);
    // A library XML in UTF-16 without BOM used to fall through to the text readers.
    let p = write_tmp(&dir, "lib.xml", &utf16le(&library_xml(), false));
    let r = read_playlist_file(&p, &no_cancel()).unwrap();
    assert_eq!(r.kind, SourceKind::AppleLibrary);
    assert_eq!(r.lists.len(), 2);
}

#[test]
fn two_songs_named_like_headers_are_a_text_list() {
    let r = read_playlist_text("Name\nIris\n", &no_cancel()).unwrap();
    assert_eq!(r.kind, SourceKind::PlainText);
    let titles: Vec<_> = r.lists[0].tracks.iter().map(|t| t.title.as_str()).collect();
    assert_eq!(titles, ["Name", "Iris"]);
}

#[test]
fn same_title_with_other_id_or_length_is_not_merged() {
    let csv = format!(
        "Track URI,Track Name,Artist Name(s),Duration (ms)\n\
         spotify:track:{ID},Intro,Band,60000\n\
         spotify:track:{ID},Intro,Band,60000\n\
         spotify:track:{ID},Intro,Band,95000\n\
         spotify:track:0000000000000000000001,Intro,Band,60000\n"
    );
    let r = read_playlist_text(&csv, &no_cancel()).unwrap();
    assert_eq!(r.lists[0].tracks.len(), 3);
    assert!(r.warnings.contains(&FileWarning::DuplicatesMerged(1)));
}

#[test]
fn unclosed_quote_after_a_header_is_a_broken_csv() {
    let r = read_playlist_text("title,artist\n\"Oops,Band\nA,B\nC,D\n", &no_cancel());
    assert_eq!(r.err(), Some(FileError::Malformed));
}

#[test]
fn a_text_list_starting_with_an_open_quote_is_read() {
    let r = read_playlist_text(
        "\"Don't Stop - Queen\nBohemian Rhapsody - Queen\n",
        &no_cancel(),
    )
    .unwrap();
    assert_eq!(r.kind, SourceKind::PlainText);
    assert_eq!(r.lists[0].tracks.len(), 2);
}

#[test]
fn utf16_library_file_with_an_emoji_at_the_sample_edge_is_read() {
    let pad = 255 - "<?xml version=\"1.0\"?><!--".len();
    let xml = library_xml().replacen(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>",
        &format!("<?xml version=\"1.0\"?><!--{}😀-->", "a".repeat(pad)),
        1,
    );
    assert!(xml.contains('😀'));
    let dir = tempfile::tempdir().unwrap();
    for bom in [false, true] {
        let p = write_tmp(&dir, "k.xml", &utf16le(&xml, bom));
        let r = read_playlist_file(&p, &no_cancel()).unwrap();
        assert_eq!(r.kind, SourceKind::AppleLibrary, "bom={bom}");
    }
}

#[test]
fn only_regular_files_are_opened() {
    let dir = tempfile::tempdir().unwrap();
    assert!(open_regular(dir.path()).is_err());
    assert!(open_regular(&dir.path().join("none")).is_err());
    let p = write_tmp(&dir, "a.txt", b"A - B\n");
    assert_eq!(open_regular(&p).unwrap().1, 6);
    // A device: refused by its type before it is opened.
    let device = if cfg!(windows) { "NUL" } else { "/dev/zero" };
    assert!(open_regular(Path::new(device)).is_err());
    assert_eq!(
        read_playlist_file(Path::new(device), &no_cancel()),
        Err(FileError::Unreadable)
    );
}

#[test]
fn list_name_drops_only_the_android_copy_prefix() {
    let name = |p: &str| super::stem_name(std::path::Path::new(p));
    assert_eq!(
        name("/cache/doc-import/8bb95c4f-Yol_listesi.csv"),
        "Yol listesi"
    );
    assert_eq!(
        name("/cache/doc-import/8bb95c4f-90'lar - pop.m3u"),
        "90'lar - pop"
    );
    assert_eq!(name("/cache/doc-import/Yol-listesi.csv"), "Yol-listesi");
    // The user's own file keeps its name.
    assert_eq!(name("/home/a/deadbeef-mix.csv"), "deadbeef-mix");
}
