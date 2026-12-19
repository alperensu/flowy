//! Yerel müzik uçtan uca (cihaz kullanmadan): klasör ekle → tara → listele → ara → aç ve
//! çöz. Gerçek ses dosyaları `flowy-audio` örnek klasöründen geçici klasöre kopyalanır;
//! kullanıcının klasörlerine ve uygulama verisine dokunulmaz.

use std::path::Path;

use flowy_app::pages::local_music::{count_text, progress_view, report_line};
use flowy_app::pages::track_row;
use flowy_audio::decoder::TrackDecoder;
use flowy_local::{LocalLibrary, ScanPhase, ScanProgress};
use flowy_store::Store;

fn fixtures() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../flowy-audio/tests/fixtures/local")
}

#[test]
fn add_folder_scan_list_search_and_decode() {
    let dir = tempfile::tempdir().unwrap();
    let music = dir.path().join("Müzik Klasörü");
    std::fs::create_dir_all(music.join("alt")).unwrap();
    let mut copied = 0;
    for (i, entry) in std::fs::read_dir(fixtures()).unwrap().enumerate() {
        let path = entry.unwrap().path();
        let target = if i % 2 == 0 {
            music.join(path.file_name().unwrap())
        } else {
            music.join("alt").join(path.file_name().unwrap())
        };
        std::fs::copy(&path, target).unwrap();
        copied += 1;
    }
    assert!(copied >= 4, "örnek dosyalar bulunamadı");

    // Veri klasörü ayrı: kapak önbelleği ve veritabanı müzik klasörünün dışında.
    let store = Store::open_in_memory().unwrap();
    let lib = LocalLibrary::new(store.clone(), dir.path().join("local-covers"));
    // Başta hiçbir klasör yok: hiçbir şey taranmaz, kitaplık boş.
    assert!(lib.roots().unwrap().is_empty());
    assert_eq!(store.local_available_count().unwrap(), 0);
    assert!(store.local_all_tracks().unwrap().is_empty());

    let root = lib.add_root(&music, None).unwrap();
    let mut phases = Vec::new();
    let mut views = Vec::new();
    let report = lib
        .scan(&root.id, &lib.scan_options(), &mut |p: &ScanProgress| {
            if phases.last() != Some(&p.phase) {
                phases.push(p.phase);
            }
            views.push(progress_view(p));
        })
        .unwrap();
    assert!(report.complete && !report.cancelled);
    assert_eq!(report.added as usize, copied);
    // Küçük klasörde yürüme ilerlemesi bildirilmez (her 200 dosyada bir); okuma ve bitiş gelir.
    assert!(phases.contains(&ScanPhase::Reading) && phases.contains(&ScanPhase::Finishing));
    assert!(views.iter().any(|(r, _)| (*r - 1.0).abs() < f32::EPSILON));
    assert!(views.iter().all(|(r, _)| *r <= 1.0));
    assert!(views.iter().all(|(_, t)| !t.is_empty()));
    assert!(report_line("Müzik", &report).contains("yeni"));

    // Liste: bütün dosyalar, hepsi çalınabilir, satırlar yerel kapak adresi taşıyabilir.
    let all = store.local_all_tracks().unwrap();
    assert_eq!(all.len(), copied);
    assert_eq!(store.local_available_count().unwrap() as usize, copied);
    assert_eq!(
        store.local_root_counts(&root.id).unwrap().0 as usize,
        copied
    );
    assert_eq!(
        count_text(copied as u64, 0).split(' ').next().unwrap(),
        copied.to_string()
    );
    assert!(store.local_unavailable_ids().unwrap().is_empty());
    for r in &all {
        let track = r.record.to_track();
        assert!(flowy_core::is_local(&track));
        let row = track_row(&track, 1, false);
        assert_eq!(row.key.as_str(), flowy_core::track_key(&track));
    }

    // Arama: başlıktan bulunur.
    let first = &all[0].record;
    let word = first.title.split_whitespace().next().unwrap().to_string();
    let found = store.local_search(&word, 10).unwrap();
    assert!(found.iter().any(|r| r.id == first.id), "{word} bulunamadı");

    // Açma ve çözme: yol kitaplıktan geçer, dosya gerçekten ses çözülür.
    for r in &all {
        let opened = lib.open_track(&r.record.id).unwrap();
        TrackDecoder::open_local(Box::new(opened.file), Some(&opened.container))
            .unwrap_or_else(|e| panic!("{} çözülemedi: {e:?}", r.record.rel_path));
    }

    // Dosya silinip yeniden taranınca kayıp olarak işaretlenir, liste yine tam gelir.
    let victim = music.join(&all[0].record.rel_path);
    std::fs::remove_file(&victim).unwrap();
    let again = lib
        .scan(&root.id, &lib.scan_options(), &mut |_: &ScanProgress| {})
        .unwrap();
    assert!(again.complete);
    assert_eq!(again.missing, 1);
    assert_eq!(store.local_unavailable_ids().unwrap().len(), 1);
    assert_eq!(store.local_all_tracks().unwrap().len(), copied);
    assert_eq!(store.local_available_count().unwrap() as usize, copied - 1);
    assert!(lib.open_track(&all[0].record.id).is_err());

    // Klasör kaldırılınca kayıtlar gider, dosyalar diskte kalır.
    assert!(lib.remove_root(&root.id).unwrap());
    assert!(store.local_all_tracks().unwrap().is_empty());
    assert!(music.join(&all[1].record.rel_path).exists());
}
