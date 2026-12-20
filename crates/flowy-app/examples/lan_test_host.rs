//! Elle deneme için LAN host'u (emülatör/telefon eşleşme testi). Gerçek kullanıcı verisine dokunmaz:
//! veri klasörü argümanla verilir. Kullanım:
//!   cargo run -p flowy-app --example lan_test_host -- <veri klasörü> <müzik klasörü> [ip]
//! Eşleşme metnini yazar; onay isteğini ekrana yazıp `<veri klasörü>/yanit.txt` dosyasındaki
//! "evet" / "hayir" ile yanıtlar (dosya yoksa bekler). Eşleşme metni her 100 sn'de yenilenir.

use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use flowy_app::lan_service::{LanService, ServiceConfig};
use flowy_lan::{ChannelApprover, private_interfaces};
use flowy_local::LocalLibrary;
use flowy_store::Store;

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let data = PathBuf::from(args.next().expect("veri klasörü"));
    let music = PathBuf::from(args.next().expect("müzik klasörü"));
    let ip: Ipv4Addr = match args.next() {
        Some(a) => a.parse()?,
        None => private_interfaces()
            .first()
            .map(|i| i.address)
            .expect("özel ağ adresi yok"),
    };
    std::fs::create_dir_all(&data)?;
    let store = Store::open(&data.join("flowy.db"))?;
    let lib = LocalLibrary::new(store.clone(), data.join("covers"));
    let (approver, requests) = ChannelApprover::new(Duration::from_secs(120));
    let answer = data.join("yanit.txt");
    std::thread::spawn(move || {
        while let Ok(req) = requests.recv() {
            println!(
                "ONAY İSTEĞİ: cihaz={:?} adres={:?} (yanıt: {} dosyasına evet/hayir)",
                req.info.label,
                req.info.peer,
                answer.display()
            );
            let _ = std::fs::remove_file(&answer);
            let allow = loop {
                if let Ok(t) = std::fs::read_to_string(&answer) {
                    break t.trim() == "evet";
                }
                std::thread::sleep(Duration::from_millis(300));
            };
            println!(
                "ONAY YANITI: {}",
                if allow { "izin verildi" } else { "reddedildi" }
            );
            req.respond(allow);
        }
    });
    let service = LanService::new(
        store,
        lib.clone(),
        &data,
        Arc::new(approver),
        ServiceConfig::default(),
    )?;
    let root = lib.add_root(&music, None)?;
    lib.scan(&root.id, &lib.scan_options(), &mut |_| {})?;
    let addr = service.enable(ip)?;
    service.host().set_root_published(&root.id, true)?;
    // İsteğe bağlı: YouTube şarkılı 2 liste + beğeniler (yalnız bu geçici veri klasöründe).
    if std::env::var_os("FLOWY_LAN_SEED").is_some() {
        let store = service.receiver().store().clone();
        // FLOWY_LAN_SEED_IDS: virgülle ayrılmış gerçek YouTube video kimlikleri (kapak denemesi);
        // yoksa uydurma kimlikler.
        let ids: Vec<String> = std::env::var("FLOWY_LAN_SEED_IDS")
            .map(|v| v.split(',').map(|s| s.trim().to_string()).collect())
            .unwrap_or_default();
        let mk = |n: u32| flowy_plugin_api::Track {
            provider: "ytmusic".into(),
            id: ids
                .get(n as usize - 1)
                .cloned()
                .unwrap_or_else(|| format!("seed{n}")),
            title: format!("Deneme şarkısı {n}"),
            artists: vec![flowy_plugin_api::ArtistRef {
                id: None,
                name: "Deneme Sanatçı".into(),
            }],
            album: None,
            duration_ms: Some(180_000),
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        };
        let a = store.create_playlist_with_tracks("16.", None, &[mk(1), mk(2), mk(3)])?;
        let b = store.create_playlist_with_tracks("laubali", None, &[mk(4), mk(5)])?;
        for t in [mk(6), mk(7)] {
            store.like(&t)?;
        }
        service
            .host()
            .set_playlist_published(a, "5a1c0de0-0000-4000-8000-0000000000a1", true)?;
        service
            .host()
            .set_playlist_published(b, "5a1c0de0-0000-4000-8000-0000000000b2", true)?;
        service.host().set_publish_likes(true)?;
    }
    println!("HOST HAZIR: {addr}");
    loop {
        let p = service.open_pairing()?;
        println!("EŞLEŞME: {}", p.text);
        std::thread::sleep(Duration::from_secs(100));
    }
}
