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
    /// Kalıcı belge kimliği → şu anki yol (yeniden adlandırmada kimlik sabit kalır).
    docs: Mutex<std::collections::HashMap<String, PathBuf>>,
    /// Kök altında aynı görünen adlı ek belge (kimlik, ad, yol).
    extra: Mutex<Vec<(String, String, PathBuf)>>,
    granted: AtomicBool,
    released: std::sync::atomic::AtomicUsize,
}

impl Fake {
    fn id_for(&self, path: &std::path::Path) -> String {
        let mut docs = self.docs.lock().unwrap();
        if let Some((id, _)) = docs.iter().find(|(_, p)| p.as_path() == path) {
            return id.clone();
        }
        let id = format!("doc:{}", docs.len() + 1);
        docs.insert(id.clone(), path.to_path_buf());
        id
    }
    fn rename(&self, from: &std::path::Path, to: &std::path::Path) {
        let id = self.id_for(from);
        std::fs::rename(from, to).unwrap();
        self.docs.lock().unwrap().insert(id, to.to_path_buf());
    }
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
    fn list(&self, root: &str, dir_id: &str) -> Result<Vec<DocEntry>, DocError> {
        self.root_status(root)?;
        let base = self.dir.lock().unwrap().clone().ok_or(DocError::NotFound)?;
        let dir = if dir_id.is_empty() {
            base
        } else {
            self.docs
                .lock()
                .unwrap()
                .get(dir_id)
                .cloned()
                .ok_or(DocError::NotFound)?
        };
        let rd = std::fs::read_dir(&dir).map_err(|_| DocError::NotFound)?;
        let mut out: Vec<DocEntry> = rd
            .flatten()
            .map(|e| {
                let m = e.metadata().unwrap();
                DocEntry {
                    id: self.id_for(&e.path()),
                    name: e.file_name().to_string_lossy().into_owned(),
                    is_dir: m.is_dir(),
                    size: m.len(),
                    mtime_ms: 1,
                }
            })
            .collect();
        if dir_id.is_empty() {
            for (id, name, path) in self.extra.lock().unwrap().iter() {
                self.docs.lock().unwrap().insert(id.clone(), path.clone());
                out.push(DocEntry {
                    id: id.clone(),
                    name: name.clone(),
                    is_dir: false,
                    size: std::fs::metadata(path).map_or(0, |m| m.len()),
                    mtime_ms: 1,
                });
            }
        }
        Ok(out)
    }
    fn open(&self, root: &str, doc_id: &str) -> Result<File, DocError> {
        self.root_status(root)?;
        let path = self
            .docs
            .lock()
            .unwrap()
            .get(doc_id)
            .cloned()
            .ok_or(DocError::NotFound)?;
        File::open(path).map_err(|_| DocError::NotFound)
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
        docs: Mutex::new(Default::default()),
        extra: Mutex::new(Vec::new()),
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
    // Başarısız (izinsiz) yeniden ekleme, aynı ağacı kullanan mevcut kökün iznini bırakmaz.
    assert!(e.lib.add_root(std::path::Path::new(URI), None).is_err());
    assert_eq!(fake.released.load(Ordering::SeqCst), 0);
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
    fake.rename(
        &e.root.join("Albüm/Gece.mp3"),
        &e.root.join("Albüm/Gece yeni.mp3"),
    );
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

    // Aynı klasörde aynı görünen adlı iki belge ayrı kimliklerle ayrı parça olur (ad çakışması
    // adres çakışması değildir) ve ikisi de çalınabilir.
    let twin = e.root.join("ikiz.mp3");
    tagged_mp3(
        &e.root,
        "ikiz.mp3",
        &Meta {
            title: "Ikiz",
            artist: "Biri",
            album: "Alb",
            track: 2,
            cover: None,
        },
    );
    fake.extra
        .lock()
        .unwrap()
        .push(("dup:1".into(), "düz.wav".into(), twin));
    put(&e.root, "düz.wav", &wav_bytes());
    let r3 = e
        .lib
        .scan(&root.id, &opts, &mut |_: &ScanProgress| {})
        .unwrap();
    assert!(r3.complete);
    let twins = e.lib.search("ikiz", 10).unwrap();
    assert_eq!(twins.len(), 1, "ikiz.mp3 de kendi adıyla indekslenir");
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
