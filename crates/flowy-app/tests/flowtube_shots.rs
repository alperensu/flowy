//! Flowtube düzenleri, Skia yazılım yüzeyinde ve yalnız örnek verilerle.
#![cfg(windows)]

#[path = "ornek/sahne.rs"]
mod sahne;

use flowy_app::{
    AppState, CardItem, HomeState, LayoutSlots, MenuState, NowState, Page, Settings, Shelf,
};
use sahne::*;
use slint::ComponentHandle;

#[test]
fn flowtube_shots() {
    let s = kur(flowy_app::flowtube::onizle, "FLOWY_FLOWTUBE_DIR");
    assert_eq!(s.ui.global::<LayoutSlots>().get_gezinme(), 9);
    s.ui.global::<NowState>()
        .set_album("Belki Alışman Lazım".into());
    s.ui.global::<HomeState>().set_shelves(raflar());
    masaustu(&s);
    println!("{} başsız Flowtube görüntüsü", s.adet.get());
}

/// Taslaktaki ana sayfa: karışık kartlı ilk raf, şarkılardan oluşan ikinci raf.
fn raflar() -> slint::ModelRc<Shelf> {
    let kart = |tur: &str, ad: &str, alt: &str, k: usize| CardItem {
        kind: tur.into(),
        id: ad.into(),
        title: ad.into(),
        subtitle: alt.into(),
        round: tur == "artist",
        art: kapak(k),
        ..Default::default()
    };
    let son = [
        ("album", "Dünya Yalan Söylüyor", "Albüm • mor ve ötesi", 11),
        ("local", "Gece yolu", "Çalma listesi • 48 şarkı", 10),
        (
            "playlist",
            "Günün karışımı",
            "Duman, Athena, Teoman ve başkaları",
            12,
        ),
        ("album", "Can Kırıkları", "Albüm • Şebnem Ferah", 7),
        ("artist", "Teoman", "Sanatçı", 15),
        ("album", "THE BOOK", "Albüm • YOASOBI", 13),
        ("album", "Ele Güne Karşı", "Albüm • MFÖ", 2),
    ];
    let sarkilar = |n: usize| {
        (0..n)
            .map(|i| {
                let s = SARKILAR[[0, 1, 7, 8, 9, 3, 4, 5, 6, 10, 11, 2][i % 12]];
                kart("track", s.0, &format!("{} • {}", s.1, s.2), s.4)
            })
            .collect::<Vec<_>>()
    };
    model(vec![
        Shelf {
            title: "Son çalınanlar".into(),
            items: model(
                son.iter()
                    .cycle()
                    .take(14)
                    .map(|k| kart(k.0, k.1, k.2, k.3))
                    .collect(),
            ),
        },
        Shelf {
            title: "Ülkende popüler".into(),
            items: model(sarkilar(20)),
        },
        Shelf {
            title: "Sana özel karışımlar".into(),
            items: model(son.iter().map(|k| kart(k.0, k.1, k.2, k.3)).collect()),
        },
    ])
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
    for (w, h) in [(640, 680), (900, 800), (1280, 800), (1920, 1080)] {
        s.cek(&format!("masa-liste-{w}"), w, h);
        for ad in ["Listede ara", "Karıştırarak çal", "Diğer seçenekler"] {
            assert!(s.var(ad), "{w}x{h}: liste denetimi yok: {ad}");
        }
    }
    s.bas("Listede ara");
    s.cek("masa-liste-ara", 1280, 800);
    s.bas("Aramayı kapat");
    s.boyut(1280, 800);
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
