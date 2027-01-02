//! Şimdi çalan paneli yerleşimi: başsız (yazılım çizicili) çizimle söz kartı ve sanatçı kartı
//! içindeki her şeyin kartın içinde kaldığını denetler. `FLOWY_RENDER_DIR` verilirse PNG yazılır.

#![cfg(visual_harness)]

use std::rc::Rc;

use i_slint_backend_testing::{ElementHandle, ElementQuery};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use slint::{ComponentHandle, ModelRc, PhysicalSize, Rgb8Pixel, SharedString, VecModel};

include!(concat!(env!("OUT_DIR"), "/visual_harness.rs"));

struct TestPlatform(Rc<MinimalSoftwareWindow>);

impl Platform for TestPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn strings(v: &[&str]) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(
        v.iter().map(|s| SharedString::from(*s)).collect::<Vec<_>>(),
    ))
}

fn rect(h: &ElementHandle) -> (f32, f32, f32, f32) {
    let p = h.absolute_position();
    let s = h.size();
    (p.x, p.y, p.x + s.width, p.y + s.height)
}

fn render(window: &MinimalSoftwareWindow, w: u32, h: u32, name: &str) {
    let mut buf = vec![Rgb8Pixel::default(); (w * h) as usize];
    for _ in 0..3 {
        slint::platform::update_timers_and_animations();
        window.request_redraw();
        window.draw_if_needed(|r| {
            r.render(&mut buf, w as usize);
        });
    }
    let Some(dir) = std::env::var("FLOWY_RENDER_DIR")
        .ok()
        .map(std::path::PathBuf::from)
    else {
        return;
    };
    std::fs::create_dir_all(&dir).expect("klasör");
    let mut raw = Vec::with_capacity(buf.len() * 3);
    for p in &buf {
        raw.extend_from_slice(&[p.r, p.g, p.b]);
    }
    image::RgbImage::from_raw(w, h, raw)
        .expect("görüntü")
        .save_with_format(dir.join(format!("{name}.png")), image::ImageFormat::Png)
        .expect("png");
}

fn inside(inner: (f32, f32, f32, f32), card: (f32, f32, f32, f32)) -> bool {
    inner.0 >= card.0 - 0.5
        && inner.1 >= card.1 - 0.5
        && inner.2 <= card.2 + 0.5
        && inner.3 <= card.3 + 0.5
}

/// Bir kartın (`id` sonekiyle) içindeki bütün Text/Rectangle/Image öğeleri kartın içinde mi.
fn check_card(ui: &VisualHarness, suffix: &'static str, what: &str, w: u32) {
    let cards: Vec<_> = ElementQuery::from_root(ui)
        .match_descendants()
        .match_predicate(move |h| h.id().is_some_and(|id| id.ends_with(suffix)))
        .find_all();
    assert!(!cards.is_empty(), "{what}: kart yok ({w})");
    let card = rect(&cards[0]);
    for kind in ["Text", "Image", "Rectangle"] {
        for h in ElementQuery::from_root(ui)
            .match_descendants()
            .match_type_name(kind)
            .find_all()
        {
            let r = rect(&h);
            // Kartın dikey bandında başlayan ve yatayda onunla kesişenleri denetle.
            let overlaps_card = r.0 < card.2 && r.2 > card.0 && r.1 >= card.1 && r.1 < card.3;
            if overlaps_card && r != card && r.2 - r.0 > 0.0 && r.3 - r.1 > 0.0 {
                assert!(
                    inside(r, card),
                    "{what}: {kind} {:?} kartın ({card:?}) dışına taşıyor, panel {w}",
                    r
                );
            }
        }
    }
}

fn setup(ui: &VisualHarness, lyrics: bool, follow: bool, long: bool) {
    let n = ui.global::<NowState>();
    let a = ui.global::<AppState>();
    let mut now = a.get_now();
    now.has_track = true;
    now.title = if long {
        "Çok uzun bir şarkı adı: Spotify Yemeği (Extended Remix) feat. Birileri".into()
    } else {
        "SPOTIFY YEMEĞİ".into()
    };
    now.artist = "AKDO, Lvbel C5".into();
    a.set_now(now);
    n.set_context_title("Arama sonuçları çalınıyor".into());
    n.set_about_id("UC123".into());
    n.set_about_name(if long {
        "Çok Uzun Bir Sanatçı Adı Burada Yer Alıyor".into()
    } else {
        "AKDO".into()
    });
    n.set_about_line("18 B abone · 2 albüm".into());
    n.set_about_can_follow(follow);
    if lyrics {
        n.set_lyrics_kind(1);
        n.set_lines(strings(&[
            "Spotify Yemeği?",
            "Evet, on, on iki tane şarkıcı davet etmişler hepsi birden sahneye çıkmış",
            "Biliyo'sun, biliyo' musun?",
            "Dördüncü satır burada",
            "Beşinci",
            "Altıncı satır",
        ]));
        n.set_current(0);
    } else {
        n.set_lyrics_kind(3);
    }
    let q = |t: &str| QueueItem {
        title: t.into(),
        artist: "Era7capone, MODIE, KERO".into(),
        artists: ModelRc::default(),
        art: Default::default(),
        art_url: "".into(),
        recommended: false,
        guest: false,
        duration: "".into(),
    };
    a.set_queue(ModelRc::new(VecModel::from(vec![
        q("CRUSH İPTAL"),
        q("LOCADA 4 MODEL"),
    ])));
}

#[test]
fn now_panel_cards_contain_their_content() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(TestPlatform(window.clone()))).expect("platform");
    let ui = VisualHarness::new().expect("pencere");
    ui.show().expect("göster");
    ui.global::<Settings>().set_motion_level(0);
    ui.set_scene(8);
    let variants: [(&str, bool, bool, bool); 4] = [
        ("tam", true, true, false),
        ("uzun", true, true, true),
        ("sozsuz", false, true, false),
        ("takipsiz", true, false, false),
    ];
    for width in [300u32, 364, 480] {
        for (name, lyrics, follow, long) in variants {
            window.set_size(PhysicalSize::new(width, 1100));
            setup(&ui, lyrics, follow, long);
            render(&window, width, 1100, "");
            check_card(&ui, "lyric-card", name, width);
            check_card(&ui, "about-card", name, width);
            render(&window, width, 1100, &format!("panel-{width}-{name}"));
        }
    }
}
