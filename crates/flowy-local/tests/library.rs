mod common;

use std::sync::atomic::Ordering;

use common::*;
use flowy_local::{LocalError, ScanProgress};

fn scan(e: &Env, root_id: &str) -> flowy_local::ScanReport {
    let opts = e.lib.scan_options();
    e.lib
        .scan(root_id, &opts, &mut |_: &ScanProgress| {})
        .unwrap()
}

fn meta<'a>(title: &'a str, artist: &'a str) -> Meta<'a> {
    Meta {
        title,
        artist,
        album: "Albüm",
        track: 1,
        cover: None,
    }
}

#[test]
fn scan_reads_tags_and_falls_back_to_the_filename() {
    let e = env();
    tagged_mp3(
        &e.root,
        "Rock/Gece.mp3",
        &meta("Gece Yarısı", "Sanatçı Bir"),
    );
    tagged_flac(
        &e.root,
        "Rock/Gün.flac",
        &meta("Gün Doğarken", "Sanatçı İki"),
    );
    put(&e.root, "etiketsiz parça.wav", &wav_bytes());
    put(&e.root, "notlar.txt", b"ses degil");
    put(&e.root, "bozuk.mp3", b"bu bir mp3 degil");

    let root = e.lib.add_root(&e.root, None).unwrap();
    assert_eq!(root.display_name, "müzik");
    let mut seen = Vec::new();
    let opts = e.lib.scan_options();
    let report = e
        .lib
        .scan(&root.id, &opts, &mut |p: &ScanProgress| seen.push(*p))
        .unwrap();
    assert!(report.complete && !report.cancelled);
    assert_eq!(report.files_seen, 4);
    assert_eq!(report.added, 3);
    assert_eq!(report.errors, 1, "bozuk.mp3");
    assert!(seen.last().unwrap().parsed >= 4);

    let all = e.lib.store().local_tracks_page(None, 0, 50).unwrap();
    assert_eq!(all.len(), 3);
    let mp3 = all.iter().find(|t| t.container == "mp3").unwrap();
    assert_eq!(mp3.title, "Gece Yarısı");
    assert_eq!(mp3.artists, vec!["Sanatçı Bir".to_string()]);
    assert_eq!(mp3.album.as_deref(), Some("Albüm"));
    assert_eq!(mp3.track_no, Some(1));
    assert!(mp3.duration_ms.unwrap() > 0);
    let flac = all.iter().find(|t| t.container == "flac").unwrap();
    assert_eq!(flac.title, "Gün Doğarken");
    let wav = all.iter().find(|t| t.container == "wav").unwrap();
    assert_eq!(wav.title, "etiketsiz parça");
    assert!(wav.artists.is_empty());

    let track = e.lib.track(&mp3.id).unwrap().unwrap();
    assert_eq!(track.provider, "local");
    assert_eq!(e.lib.search("gece yarisi", 10).unwrap().len(), 1);
    assert_eq!(e.lib.search("sanatci", 10).unwrap().len(), 2);
}

#[test]
fn embedded_cover_becomes_a_bounded_thumbnail() {
    let e = env();
    let m = Meta {
        cover: Some(png(1400, 700)),
        ..meta("Kapaklı", "A")
    };
    tagged_mp3(&e.root, "a.mp3", &m);
    tagged_flac(
        &e.root,
        "b.flac",
        &Meta {
            cover: Some(png(1400, 700)),
            ..meta("Kapaklı 2", "A")
        },
    );
    let root = e.lib.add_root(&e.root, None).unwrap();
    scan(&e, &root.id);
    let rows = e.lib.store().local_tracks_page(None, 0, 10).unwrap();
    let key = rows[0].cover_key.clone().expect("cover key");
    assert_eq!(
        rows[0].cover_key, rows[1].cover_key,
        "same picture, one file"
    );
    let path = e.lib.cover_file(&key).unwrap();
    let (w, h) = image::ImageReader::open(path)
        .unwrap()
        .with_guessed_format()
        .unwrap()
        .into_dimensions()
        .unwrap();
    assert_eq!((w, h), (512, 256));
    let art = e.lib.store().local_artwork(&key).unwrap().unwrap();
    assert_eq!((art.width, art.height), (512, 256));
    assert!(
        e.lib.track(&rows[0].id).unwrap().unwrap().thumbnails[0]
            .url
            .starts_with("local-cover:")
    );
}

#[test]
fn oversized_cover_is_dropped_but_the_track_stays() {
    let e = env();
    let mut big = png(8, 8);
    big.extend(vec![0u8; 5 * 1024 * 1024]);
    tagged_mp3(
        &e.root,
        "a.mp3",
        &Meta {
            cover: Some(big),
            ..meta("Büyük Kapak", "A")
        },
    );
    let root = e.lib.add_root(&e.root, None).unwrap();
    let r = scan(&e, &root.id);
    assert!(r.complete);
    let rows = e.lib.store().local_tracks_page(None, 0, 10).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].cover_key, None);
}

#[test]
fn rescan_marks_deleted_files_missing_and_keeps_rows() {
    let e = env();
    tagged_mp3(&e.root, "a.mp3", &meta("Bir", "A"));
    tagged_mp3(&e.root, "b.mp3", &meta("İki", "A"));
    let root = e.lib.add_root(&e.root, None).unwrap();
    scan(&e, &root.id);
    let b = e.lib.store().local_search("iki", 5).unwrap().remove(0);

    std::fs::remove_file(e.root.join("b.mp3")).unwrap();
    let r = scan(&e, &root.id);
    assert!(r.complete);
    assert_eq!(r.missing, 1);
    assert_eq!(r.unchanged, 1);
    let row = e.lib.store().local_track(&b.id).unwrap().unwrap();
    assert!(!row.available);
    assert!(matches!(
        e.lib.open_track(&b.id),
        Err(LocalError::Unavailable)
    ));
    assert!(e.lib.search("iki", 5).unwrap().is_empty());

    // The file comes back unchanged: same row, available again.
    tagged_mp3(&e.root, "b.mp3", &meta("İki", "A"));
    let r = scan(&e, &root.id);
    assert!(r.complete);
    let again = e.lib.store().local_search("iki", 5).unwrap();
    assert_eq!(again.len(), 1, "one row, not two: {r:?}");
}

#[test]
fn cancelled_scan_changes_nothing() {
    let e = env();
    tagged_mp3(&e.root, "a.mp3", &meta("Bir", "A"));
    tagged_mp3(&e.root, "b.mp3", &meta("İki", "A"));
    let root = e.lib.add_root(&e.root, None).unwrap();
    scan(&e, &root.id);
    std::fs::remove_file(e.root.join("b.mp3")).unwrap();

    let opts = e.lib.scan_options();
    opts.cancel.store(true, Ordering::Relaxed);
    let r = e
        .lib
        .scan(&root.id, &opts, &mut |_: &ScanProgress| {})
        .unwrap();
    assert!(r.cancelled && !r.complete);
    assert_eq!(e.lib.store().local_root_counts(&root.id).unwrap(), (2, 0));
}

#[test]
fn unreachable_root_fails_without_touching_the_catalog() {
    let e = env();
    tagged_mp3(&e.root, "a.mp3", &meta("Bir", "A"));
    let root = e.lib.add_root(&e.root, None).unwrap();
    scan(&e, &root.id);
    std::fs::remove_dir_all(&e.root).unwrap();
    let opts = e.lib.scan_options();
    assert!(
        e.lib
            .scan(&root.id, &opts, &mut |_: &ScanProgress| {})
            .is_err()
    );
    assert_eq!(e.lib.store().local_root_counts(&root.id).unwrap(), (1, 0));
}

#[test]
fn moved_file_keeps_its_uuid_and_a_different_file_does_not() {
    let e = env();
    tagged_mp3(&e.root, "a.mp3", &meta("Taşınan", "A"));
    tagged_mp3(&e.root, "b.mp3", &meta("Değişen", "A"));
    let root = e.lib.add_root(&e.root, None).unwrap();
    scan(&e, &root.id);
    let moved = e.lib.store().local_search("tasinan", 5).unwrap().remove(0);
    let replaced = e.lib.store().local_search("degisen", 5).unwrap().remove(0);

    std::fs::create_dir_all(e.root.join("Yeni")).unwrap();
    std::fs::rename(e.root.join("a.mp3"), e.root.join("Yeni/a yeni ad.mp3")).unwrap();
    // b is replaced by a file with other tags and another name.
    std::fs::remove_file(e.root.join("b.mp3")).unwrap();
    tagged_mp3(&e.root, "c.mp3", &meta("Başka Şarkı", "B"));

    let r = scan(&e, &root.id);
    assert!(r.complete);
    assert_eq!(r.moved, 1);
    assert_eq!(r.added, 1);
    assert_eq!(r.missing, 1);

    let now = e.lib.store().local_track(&moved.id).unwrap().unwrap();
    assert!(now.available);
    assert_eq!(now.rel_path, "Yeni/a yeni ad.mp3");
    assert!(e.lib.open_track(&moved.id).is_ok());
    let old = e.lib.store().local_track(&replaced.id).unwrap().unwrap();
    assert!(!old.available);
    let fresh = e.lib.store().local_search("baska", 5).unwrap().remove(0);
    assert_ne!(fresh.id, replaced.id);
}

#[test]
fn open_track_returns_the_file_and_its_length() {
    let e = env();
    put(&e.root, "x.wav", &wav_bytes());
    let root = e.lib.add_root(&e.root, None).unwrap();
    scan(&e, &root.id);
    let t = e
        .lib
        .store()
        .local_tracks_page(None, 0, 5)
        .unwrap()
        .remove(0);
    let opened = e.lib.open_track(&t.id).unwrap();
    assert_eq!(opened.len, wav_bytes().len() as u64);
    assert_eq!(opened.container, "wav");
    assert!(matches!(
        e.lib.open_track("yok"),
        Err(LocalError::UnknownTrack)
    ));
}

#[test]
fn roots_cannot_overlap_or_be_devices() {
    let e = env();
    std::fs::create_dir_all(e.root.join("alt")).unwrap();
    e.lib.add_root(&e.root, None).unwrap();
    assert!(e.lib.add_root(&e.root.join("alt"), None).is_err());
    assert!(e.lib.add_root(e.root.parent().unwrap(), None).is_err());
    assert!(e.lib.add_root(&e.root.join("yok"), None).is_err());
    assert!(
        e.lib
            .add_root(std::path::Path::new(r"\\.\C:\"), None)
            .is_err()
    );
    put(&e.root, "dosya.txt", b"x");
    assert!(e.lib.add_root(&e.root.join("dosya.txt"), None).is_err());
}

#[test]
fn removing_a_root_drops_rows_but_not_files() {
    let e = env();
    put(&e.root, "x.wav", &wav_bytes());
    let root = e.lib.add_root(&e.root, None).unwrap();
    scan(&e, &root.id);
    assert!(e.lib.remove_root(&root.id).unwrap());
    assert!(
        e.lib
            .store()
            .local_tracks_page(None, 0, 5)
            .unwrap()
            .is_empty()
    );
    assert!(e.root.join("x.wav").exists());
}

#[test]
fn a_second_scan_of_the_same_root_is_refused_while_one_runs() {
    let e = env();
    tagged_mp3(&e.root, "a.mp3", &meta("Bir", "A"));
    let root = e.lib.add_root(&e.root, None).unwrap();
    let opts = e.lib.scan_options();
    let mut nested_failed = false;
    e.lib
        .scan(&root.id, &opts, &mut |_: &ScanProgress| {
            let o = e.lib.scan_options();
            nested_failed |= e.lib.scan(&root.id, &o, &mut |_| {}).is_err();
        })
        .unwrap();
    assert!(nested_failed);
    // The lock is released afterwards.
    scan(&e, &root.id);
}

#[test]
fn an_incomplete_walk_marks_nothing_missing_and_moves_nothing() {
    let e = env();
    tagged_mp3(&e.root, "a.mp3", &meta("Bir", "A"));
    let root = e.lib.add_root(&e.root, None).unwrap();
    scan(&e, &root.id);
    // A folder deeper than the depth cap cannot be fully walked.
    let mut deep = String::new();
    for i in 0..34 {
        deep.push_str(&format!("d{i}/"));
    }
    std::fs::create_dir_all(e.root.join(&deep)).unwrap();
    std::fs::remove_file(e.root.join("a.mp3")).unwrap();
    // A copy of the vanished file appears elsewhere with the same size, time and tags.
    let r = scan(&e, &root.id);
    assert!(r.incomplete_walk && !r.complete);
    assert_eq!(e.lib.store().local_root_counts(&root.id).unwrap(), (1, 0));
}

#[test]
fn a_changed_file_at_the_same_path_keeps_its_uuid_only_for_the_same_recording() {
    let e = env();
    tagged_mp3(&e.root, "a.mp3", &meta("Şarkı", "A"));
    let root = e.lib.add_root(&e.root, None).unwrap();
    scan(&e, &root.id);
    let old = e.lib.store().local_search("sarki", 5).unwrap().remove(0);

    // Same recording, tag touched (track number): same UUID.
    std::thread::sleep(std::time::Duration::from_millis(30));
    tagged_mp3(
        &e.root,
        "a.mp3",
        &Meta {
            track: 7,
            ..meta("Şarkı", "A")
        },
    );
    let r = scan(&e, &root.id);
    assert_eq!(r.updated, 1);
    assert_eq!(
        e.lib.store().local_search("sarki", 5).unwrap()[0].id,
        old.id
    );

    // Another recording dropped on the same name: new UUID, the old one is not reused.
    std::thread::sleep(std::time::Duration::from_millis(30));
    std::fs::remove_file(e.root.join("a.mp3")).unwrap();
    tagged_mp3(&e.root, "a.mp3", &meta("Tamamen Başka", "B"));
    scan(&e, &root.id);
    let fresh = e.lib.store().local_search("baska", 5).unwrap().remove(0);
    assert_ne!(fresh.id, old.id);
    assert!(
        !e.lib
            .store()
            .local_track(&old.id)
            .unwrap()
            .unwrap()
            .available
    );
}

#[test]
fn renaming_an_untagged_file_keeps_its_uuid() {
    let e = env();
    put(&e.root, "ilk ad.wav", &wav_bytes());
    let root = e.lib.add_root(&e.root, None).unwrap();
    scan(&e, &root.id);
    let old = e
        .lib
        .store()
        .local_tracks_page(None, 0, 5)
        .unwrap()
        .remove(0);
    std::fs::rename(e.root.join("ilk ad.wav"), e.root.join("ikinci ad.wav")).unwrap();
    let r = scan(&e, &root.id);
    assert_eq!(r.moved, 1);
    let now = e
        .lib
        .store()
        .local_tracks_page(None, 0, 5)
        .unwrap()
        .remove(0);
    assert_eq!(now.id, old.id);
    assert_eq!(now.title, "ikinci ad");
}

#[test]
fn ambiguous_identical_files_do_not_steal_a_uuid() {
    let e = env();
    put(&e.root, "a.wav", &wav_bytes());
    let root = e.lib.add_root(&e.root, None).unwrap();
    scan(&e, &root.id);
    let old = e
        .lib
        .store()
        .local_tracks_page(None, 0, 5)
        .unwrap()
        .remove(0);
    // Two identical copies appear and the original goes away: no unique answer.
    let bytes = wav_bytes();
    std::fs::remove_file(e.root.join("a.wav")).unwrap();
    put(&e.root, "b.wav", &bytes);
    put(&e.root, "c.wav", &bytes);
    let src = std::fs::metadata(e.root.join("b.wav"))
        .unwrap()
        .modified()
        .unwrap();
    let f = std::fs::File::options()
        .write(true)
        .open(e.root.join("c.wav"))
        .unwrap();
    f.set_modified(src).unwrap();
    let r = scan(&e, &root.id);
    assert_eq!(r.moved, 0, "{r:?}");
    assert!(
        !e.lib
            .store()
            .local_track(&old.id)
            .unwrap()
            .unwrap()
            .available
    );
}

#[test]
fn oversized_or_compressed_id3_tags_are_refused_without_blowing_memory() {
    let e = env();
    // Header announcing a 200 MiB tag.
    let mut big = b"ID3\x04\x00\x00".to_vec();
    big.extend([0x5f, 0x7f, 0x7f, 0x7f]);
    big.extend(mp3_bytes());
    put(&e.root, "dev.mp3", &big);
    // A compressed (zlib) APIC frame claiming a huge inflated size.
    let mut frame_body = Vec::new();
    frame_body.extend([0x0f, 0x7f, 0x7f, 0x7f]); // data length indicator: ~256 MiB
    frame_body.extend([0x78, 0x9c, 0x03, 0x00, 0x00, 0x00, 0x00, 0x01]);
    let mut tag = b"ID3\x04\x00\x00".to_vec();
    let size = 10 + frame_body.len();
    tag.extend([0, 0, ((size >> 7) & 0x7f) as u8, (size & 0x7f) as u8]);
    tag.extend(b"APIC");
    let len = frame_body.len();
    tag.extend([0, 0, ((len >> 7) & 0x7f) as u8, (len & 0x7f) as u8]);
    tag.extend([0x00, 0x09]); // compression + data length indicator
    tag.extend(frame_body);
    tag.extend(mp3_bytes());
    put(&e.root, "zip.mp3", &tag);
    tagged_mp3(&e.root, "iyi.mp3", &meta("İyi", "A"));
    let root = e.lib.add_root(&e.root, None).unwrap();
    let r = scan(&e, &root.id);
    assert!(r.complete);
    let rows = e.lib.store().local_tracks_page(None, 0, 10).unwrap();
    assert!(rows.iter().any(|t| t.title == "İyi"));
    assert!(
        rows.iter().all(|t| t.title != "dev"),
        "oversized tag refused"
    );
    assert!(rows.iter().all(|t| t.cover_key.is_none()));
}

fn only_row(e: &Env, title_word: &str) -> flowy_store::LocalTrackRecord {
    e.lib.store().local_search(title_word, 5).unwrap().remove(0)
}

#[test]
fn same_path_same_file_keeps_the_uuid_even_when_everything_changed() {
    let e = env();
    tagged_mp3(&e.root, "a.mp3", &meta("Eski Başlık", "A"));
    let root = e.lib.add_root(&e.root, None).unwrap();
    scan(&e, &root.id);
    let old = only_row(&e, "eski");
    // Rewritten in place (same file): other title, artist and size.
    std::thread::sleep(std::time::Duration::from_millis(30));
    let mut f = mp3_bytes();
    f.extend(mp3_bytes());
    put(&e.root, "a.mp3", &f);
    write_tags(
        &e.root.join("a.mp3"),
        lofty::tag::TagType::Id3v2,
        &meta("Yepyeni", "Z"),
    );
    let r = scan(&e, &root.id);
    assert_eq!(r.updated, 1, "{r:?}");
    let now = only_row(&e, "yepyeni");
    assert_eq!(now.id, old.id);
    assert!(e.lib.store().local_search("eski", 5).unwrap().is_empty());
}

#[test]
fn same_path_different_file_gets_a_new_uuid_and_the_old_row_goes_missing() {
    let e = env();
    tagged_mp3(&e.root, "a.mp3", &meta("Aynı Ad", "A"));
    let root = e.lib.add_root(&e.root, None).unwrap();
    scan(&e, &root.id);
    let old = only_row(&e, "ayni");
    std::fs::remove_file(e.root.join("a.mp3")).unwrap();
    // Identical tags, but a different file (new file id).
    std::thread::sleep(std::time::Duration::from_millis(30));
    tagged_mp3(&e.root, "a.mp3", &meta("Aynı Ad", "A"));
    scan(&e, &root.id);
    let now = only_row(&e, "ayni");
    assert_ne!(now.id, old.id);
    assert!(
        !e.lib
            .store()
            .local_track(&old.id)
            .unwrap()
            .unwrap()
            .available
    );
}

#[test]
fn a_renamed_file_keeps_its_uuid_even_with_new_tags() {
    let e = env();
    tagged_mp3(&e.root, "a.mp3", &meta("Önce", "A"));
    let root = e.lib.add_root(&e.root, None).unwrap();
    scan(&e, &root.id);
    let old = only_row(&e, "once");
    std::fs::rename(e.root.join("a.mp3"), e.root.join("b.mp3")).unwrap();
    write_tags(
        &e.root.join("b.mp3"),
        lofty::tag::TagType::Id3v2,
        &meta("Sonra", "B"),
    );
    let r = scan(&e, &root.id);
    assert_eq!(r.moved, 1, "{r:?}");
    let now = only_row(&e, "sonra");
    assert_eq!(now.id, old.id);
    assert_eq!(now.rel_path, "b.mp3");
}

#[test]
fn a_moved_file_still_moves_when_another_file_takes_its_old_path() {
    let e = env();
    tagged_mp3(&e.root, "a.mp3", &meta("Gezgin", "A"));
    let root = e.lib.add_root(&e.root, None).unwrap();
    scan(&e, &root.id);
    let old = only_row(&e, "gezgin");
    std::fs::rename(e.root.join("a.mp3"), e.root.join("c.mp3")).unwrap();
    tagged_mp3(&e.root, "a.mp3", &meta("Yabancı", "B"));
    let r = scan(&e, &root.id);
    assert_eq!(r.moved, 1, "{r:?}");
    assert_eq!(only_row(&e, "gezgin").id, old.id);
    assert_eq!(only_row(&e, "gezgin").rel_path, "c.mp3");
    assert_ne!(only_row(&e, "yabanci").id, old.id);
}

#[test]
fn a_replaced_file_in_an_interim_batch_is_not_marked_missing_by_a_cancelled_scan() {
    let e = env();
    tagged_mp3(&e.root, "a.mp3", &meta("Bir", "A"));
    tagged_mp3(&e.root, "b.mp3", &meta("İki", "A"));
    let root = e.lib.add_root(&e.root, None).unwrap();
    scan(&e, &root.id);
    let b = only_row(&e, "iki");
    std::fs::remove_file(e.root.join("b.mp3")).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(30));
    tagged_mp3(&e.root, "b.mp3", &meta("Başka", "B"));
    for i in 0..6 {
        tagged_mp3(
            &e.root,
            &format!("yeni{i}.mp3"),
            &meta(&format!("Yeni {i}"), "C"),
        );
    }
    let mut opts = e.lib.scan_options();
    opts.batch_size = 1;
    let cancel = opts.cancel.clone();
    let r = e
        .lib
        .scan(&root.id, &opts, &mut |p: &ScanProgress| {
            if p.parsed >= 3 {
                cancel.store(true, Ordering::Relaxed);
            }
        })
        .unwrap();
    assert!(r.cancelled && !r.complete);
    let row = e.lib.store().local_track(&b.id).unwrap().unwrap();
    assert!(row.available, "old row untouched");
    assert_eq!(row.rel_path, "b.mp3");
    assert_eq!(e.lib.store().local_root_counts(&root.id).unwrap().1, 0);
}

#[test]
fn thousands_of_identical_files_match_quickly() {
    let e = env();
    let bytes = wav_bytes();
    let n = 2000;
    for i in 0..n {
        put(&e.root, &format!("k{i}.wav"), &bytes);
    }
    let root = e.lib.add_root(&e.root, None).unwrap();
    let mut opts = e.lib.scan_options();
    opts.workers = 2;
    e.lib
        .scan(&root.id, &opts, &mut |_: &ScanProgress| {})
        .unwrap();
    // Rename every file: identical size, tags and (nearly) time; only the file ids tell.
    for i in 0..n {
        std::fs::rename(
            e.root.join(format!("k{i}.wav")),
            e.root.join(format!("z{i}.wav")),
        )
        .unwrap();
    }
    let started = std::time::Instant::now();
    let r = e
        .lib
        .scan(&root.id, &opts, &mut |_: &ScanProgress| {})
        .unwrap();
    assert!(r.complete, "{r:?}");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(60),
        "{:?}",
        started.elapsed()
    );
    if r.moved == 0 {
        // No usable file ids on this file system: identical files are ambiguous and must not
        // be paired at random.
        assert_eq!(r.missing, n as u64);
    } else {
        assert_eq!(r.moved, n as u64);
        assert_eq!(r.missing, 0);
    }
}

/// Replaces `name` with a new file of the same bytes and the same modification time.
fn replace_keeping_size_and_mtime(e: &Env, name: &str) {
    let path = e.root.join(name);
    let bytes = std::fs::read(&path).unwrap();
    let mtime = std::fs::metadata(&path).unwrap().modified().unwrap();
    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, &bytes).unwrap();
    let f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    f.set_modified(mtime).unwrap();
}

#[test]
fn a_replaced_file_with_the_same_size_and_mtime_is_a_new_track() {
    let e = env();
    tagged_mp3(&e.root, "a.mp3", &meta("Kopya", "A"));
    let root = e.lib.add_root(&e.root, None).unwrap();
    scan(&e, &root.id);
    let old = only_row(&e, "kopya");
    assert!(old.native_file_key.is_some());
    replace_keeping_size_and_mtime(&e, "a.mp3");
    let r = scan(&e, &root.id);
    assert_eq!(r.unchanged, 0, "{r:?}");
    assert_eq!(r.added, 1, "{r:?}");
    let now = only_row(&e, "kopya");
    assert_ne!(now.id, old.id);
    assert!(
        !e.lib
            .store()
            .local_track(&old.id)
            .unwrap()
            .unwrap()
            .available
    );
}

#[test]
fn an_unchanged_file_without_a_stored_file_key_gets_it_filled() {
    let e = env();
    tagged_mp3(&e.root, "a.mp3", &meta("Anahtarsız", "A"));
    let root = e.lib.add_root(&e.root, None).unwrap();
    scan(&e, &root.id);
    let mut rec = only_row(&e, "anahtarsiz");
    let key = rec.native_file_key.clone().expect("file key");
    rec.native_file_key = None;
    e.lib.store().local_upsert_tracks(&[rec.clone()]).unwrap();
    assert!(only_row(&e, "anahtarsiz").native_file_key.is_none());
    let r = scan(&e, &root.id);
    assert_eq!((r.unchanged, r.added), (1, 0), "{r:?}");
    let now = only_row(&e, "anahtarsiz");
    assert_eq!(now.id, rec.id);
    assert_eq!(now.native_file_key.as_deref(), Some(key.as_str()));
}

#[test]
fn a_cancelled_final_commit_does_not_count_pending_additions() {
    let e = env();
    tagged_mp3(&e.root, "a.mp3", &meta("Birinci", "A"));
    let root = e.lib.add_root(&e.root, None).unwrap();
    scan(&e, &root.id);
    let old = only_row(&e, "birinci");
    std::fs::remove_file(e.root.join("a.mp3")).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(30));
    tagged_mp3(&e.root, "a.mp3", &meta("Birinci", "B"));
    let opts = e.lib.scan_options();
    let cancel = opts.cancel.clone();
    let r = e
        .lib
        .scan(&root.id, &opts, &mut |p: &ScanProgress| {
            // The last progress call before the commit transaction.
            if p.phase == flowy_local::ScanPhase::Finishing {
                cancel.store(true, Ordering::Relaxed);
            }
        })
        .unwrap();
    assert!(r.cancelled && !r.complete, "{r:?}");
    assert_eq!((r.added, r.moved, r.missing), (0, 0, 0), "{r:?}");
    assert!(
        e.lib
            .store()
            .local_track(&old.id)
            .unwrap()
            .unwrap()
            .available
    );
}
