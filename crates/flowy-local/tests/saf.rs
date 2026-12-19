//! SAF yolu: sahte bir sağlayıcıyla (klasör ağacı → `File`) tarama, açma, izin kaybı.

mod common;

use std::fs::File;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use common::*;
use flowy_local::saf::{DocEntry, DocError, DocProvider};
use flowy_local::{LocalError, ScanProgress};

const URI: &str = "content://sahte/tree/muzik";

struct Fake {
    dir: Mutex<Option<PathBuf>>,
    granted: AtomicBool,
    released: std::sync::atomic::AtomicUsize,
}

impl DocProvider for Fake {
    fn root_name(&self, _root: &str) -> Option<String> {
        Some("Sahte müzik".into())
    }
    fn root_status(&self, root: &str) -> Result<(), DocError> {
        if !root.starts_with(URI) || !self.granted.load(Ordering::SeqCst) {
            return Err(DocError::PermissionLost);
        }
        Ok(())
    }
    fn list(&self, root: &str, rel_dir: &str) -> Result<Vec<DocEntry>, DocError> {
        self.root_status(root)?;
        let base = self.dir.lock().unwrap().clone().ok_or(DocError::NotFound)?;
        let dir = if rel_dir.is_empty() {
            base
        } else {
            base.join(rel_dir)
        };
        let rd = std::fs::read_dir(dir).map_err(|_| DocError::NotFound)?;
        Ok(rd
            .flatten()
            .map(|e| {
                let m = e.metadata().unwrap();
                DocEntry {
                    name: e.file_name().to_string_lossy().into_owned(),
                    is_dir: m.is_dir(),
                    size: m.len(),
                    mtime_ms: 1,
                }
            })
            .collect())
    }
    fn open(&self, root: &str, rel: &str) -> Result<File, DocError> {
        self.root_status(root)?;
        let base = self.dir.lock().unwrap().clone().ok_or(DocError::NotFound)?;
        File::open(base.join(rel)).map_err(|_| DocError::NotFound)
    }
    fn release(&self, _root: &str) {
        self.released.fetch_add(1, Ordering::SeqCst);
    }
    fn pick_folder(&self, done: Box<dyn FnOnce(Option<String>) + Send>) -> bool {
        done(Some(URI.into()));
        true
    }
}

#[test]
fn saf_root_scans_opens_and_recovers_after_permission_loss() {
    let e = env();
    tagged_mp3(
        &e.root,
        "Albüm/Gece.mp3",
        &Meta {
            title: "Gece",
            artist: "Biri",
            album: "Alb",
            track: 1,
            cover: None,
        },
    );
    put(&e.root, "düz.wav", &wav_bytes());
    put(&e.root, "not.txt", b"x");
    let fake = Arc::new(Fake {
        dir: Mutex::new(Some(e.root.clone())),
        granted: AtomicBool::new(true),
        released: std::sync::atomic::AtomicUsize::new(0),
    });
    flowy_local::saf::set_provider(fake.clone());

    let root = e.lib.add_root(std::path::Path::new(URI), None).unwrap();
    assert_eq!(root.display_name, "Sahte müzik");
    // Aynı klasör yeniden seçilince mevcut kök döner (izin yenileme).
    assert_eq!(
        e.lib.add_root(std::path::Path::new(URI), None).unwrap().id,
        root.id
    );

    let opts = e.lib.scan_options();
    let report = e
        .lib
        .scan(&root.id, &opts, &mut |_: &ScanProgress| {})
        .unwrap();
    assert!(report.complete);
    assert_eq!(report.added, 2);
    let tracks = e.lib.search("gece", 10).unwrap();
    assert_eq!(tracks.len(), 1);
    let id = tracks[0].id.clone();
    let opened = e
        .lib
        .open_track(id.trim_start_matches("flowy-local:"))
        .or_else(|_| e.lib.open_track(&id));
    assert!(opened.is_ok(), "{opened:?}");

    // İzin geri alındı: tarama temiz hata verir, açma BadRoot; çökme yok.
    fake.granted.store(false, Ordering::SeqCst);
    assert!(
        e.lib
            .scan(&root.id, &opts, &mut |_: &ScanProgress| {})
            .is_err()
    );
    assert!(matches!(e.lib.open_track(&id), Err(LocalError::BadRoot)));
    // Yeniden verilince her şey geri gelir.
    fake.granted.store(true, Ordering::SeqCst);
    assert!(e.lib.open_track(&id).is_ok());
    // Dosya silindi: Unavailable (kurtarma), BadRoot değil.
    std::fs::remove_file(e.root.join("düz.wav")).unwrap();
    let r2 = e
        .lib
        .scan(&root.id, &opts, &mut |_: &ScanProgress| {})
        .unwrap();
    assert_eq!(r2.missing, 1);

    // Yeniden adlandırma: SAF'ta dosya sistemi kimliği kalıcı kimlik sayılmaz; boyut/süre/etiket
    // imzasıyla aynı parça (aynı kimlik) kalır, kayıtlı listeler ve beğeniler korunur.
    std::fs::rename(
        e.root.join("Albüm/Gece.mp3"),
        e.root.join("Albüm/Gece yeni.mp3"),
    )
    .unwrap();
    e.lib
        .scan(&root.id, &opts, &mut |_: &ScanProgress| {})
        .unwrap();
    let after = e.lib.search("gece", 10).unwrap();
    assert_eq!(after.len(), 1);
    assert_eq!(
        after[0].id, id,
        "yeniden adlandırma parça kimliğini korumalı"
    );
    assert!(e.lib.open_track(&id).is_ok());

    // İç içe SAF klasörü (aynı sağlayıcıda alt klasör) iki kez indekslenmez.
    let nested = format!("{URI}%2FAlb%C3%BCm");
    assert!(e.lib.add_root(std::path::Path::new(&nested), None).is_err());
    // Reddedilen klasörün izni de bırakılır (gerçek sağlayıcıda seçici izni almış olurdu).
    assert_eq!(fake.released.load(Ordering::SeqCst), 1);
    // Kök kaldırılınca kalıcı izin bırakılır.
    assert!(e.lib.remove_root(&root.id).unwrap());
    assert_eq!(fake.released.load(Ordering::SeqCst), 2);
}
