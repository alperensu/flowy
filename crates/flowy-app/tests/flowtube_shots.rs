//! Flowtube düzenleri, Skia yazılım yüzeyinde ve yalnız örnek verilerle.
#![cfg(windows)]

#[path = "ornek/sahne.rs"]
mod sahne;

use flowy_app::{AppState, LayoutSlots, MenuState, NowState, Page, Settings};
use sahne::*;
use slint::ComponentHandle;

#[test]
fn flowtube_shots() {
    let s = kur(flowy_app::flowtube::onizle, "FLOWY_FLOWTUBE_DIR");
    assert_eq!(s.ui.global::<LayoutSlots>().get_gezinme(), 9);
    s.ui.global::<NowState>()
        .set_album("Belki Alışman Lazım".into());
    masaustu(&s);
    println!("{} başsız Flowtube görüntüsü", s.adet.get());
}

fn masaustu(s: &Sahne) {
    let app = s.ui.global::<AppState>();
    let ayar = s.ui.global::<Settings>();
    app.set_panel_open(true);
    s.sayfa(Page::Home);
    for (w, h) in [(640, 680), (900, 800), (1280, 800), (1920, 1080)] {
        s.cek(&format!("masa-ana-{w}"), w, h);
        for ad in ["Şarkı konumu", "Duraklat", "Ana sayfa", "Ayarlar"] {
            assert!(s.var(ad), "{w}x{h}: denetim yok: {ad}");
        }
        s.sigar(&["Önceki", "Duraklat", "Sonraki"]);
    }
    ayar.set_text_scale(1.2);
    s.cek("masa-ana-120", 1280, 800);
    ayar.set_text_scale(1.0);
    s.sayfa(Page::Playlist);
    s.cek("masa-liste", 1280, 800);
    menu(s, 958.0, 180.0);
    s.cek("masa-menu", 1280, 800);
    s.ui.global::<MenuState>().set_open(false);
    s.sayfa(Page::NowPlaying);
    s.cek("masa-calan", 1280, 800);
    arama(s);
    s.sayfa(Page::Search);
    s.cek("masa-ara", 1280, 800);
    for (p, ad) in [
        (Page::Library, "kitaplik"),
        (Page::Artist, "sanatci"),
        (Page::Statistics, "istatistik"),
        (Page::Settings, "ayarlar"),
    ] {
        s.sayfa(p);
        s.cek(&format!("masa-{ad}"), 1280, 800);
    }
}
