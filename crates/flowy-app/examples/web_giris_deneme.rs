//! Giriş penceresini elle denemek için: ana ve çocuk süreç yolunun ikisi de gerçek koddur, ama
//! uygulama, veritabanı ve anahtar deposu açılmaz. Çerezler hiçbir yere yazılmaz; yalnız sonucun
//! türü yazdırılır. Kullanım:
//!   cargo run -p flowy-app --example web_giris_deneme -- <önbellek klasörü> [kaç sn sonra vazgeç]

use std::path::PathBuf;
use std::time::{Duration, Instant};

use flowy_app::web_login::{self, Outcome};

fn main() {
    if web_login::run_child_if_requested() {
        return;
    }
    let mut args = std::env::args_os().skip(1);
    let cache = PathBuf::from(args.next().expect("önbellek klasörü"));
    let limit = args
        .next()
        .and_then(|text| text.to_str()?.parse().ok())
        .map(Duration::from_secs);
    let root = web_login::profiles_root(&cache);
    let started = Instant::now();
    let outcome = web_login::run(&root, "tr", || {
        limit.is_some_and(|limit| started.elapsed() > limit)
    });
    match outcome {
        Outcome::Cookies(_) => println!("sonuç: giriş yapıldı"),
        Outcome::Cancelled => println!("sonuç: vazgeçildi"),
        Outcome::Failed(why) => println!("sonuç: olmadı ({why:?})"),
    }
    // Profil arka planda silinir.
    while root.read_dir().is_ok_and(|mut left| left.next().is_some()) {
        if started.elapsed() > Duration::from_secs(16 * 60) {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    println!(
        "profil silindi: {}",
        !root.read_dir().is_ok_and(|mut left| left.next().is_some())
    );
}
