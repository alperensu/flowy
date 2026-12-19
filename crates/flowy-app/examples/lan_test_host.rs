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
    println!("HOST HAZIR: {addr}");
    loop {
        let p = service.open_pairing()?;
        println!("EŞLEŞME: {}", p.text);
        std::thread::sleep(Duration::from_secs(100));
    }
}
