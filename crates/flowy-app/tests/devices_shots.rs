//! Ayarlar → Cihazlar, onay kutusu, bağlanma akışı ve Kitaplık → Cihazlarımdan çizimi (görsel
//! koşum, başsız). IP, ad ve eşleşme metni ÖRNEKTİR (gerçek bir cihaza ait değil).
//! `FLOWY_RENDER_DIR` verilirse PNG yazılır.

#![cfg(visual_harness)]

use std::rc::Rc;

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use slint::{ComponentHandle, ModelRc, PhysicalSize, Rgb8Pixel, VecModel};

include!(concat!(env!("OUT_DIR"), "/visual_harness.rs"));

struct TestPlatform(Rc<MinimalSoftwareWindow>);

impl Platform for TestPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

fn render(window: &MinimalSoftwareWindow, w: u32, h: u32, name: &str) {
    window.set_size(PhysicalSize::new(w, h));
    let mut buf = vec![Rgb8Pixel::default(); (w * h) as usize];
    for _ in 0..3 {
        slint::platform::update_timers_and_animations();
        window.request_redraw();
        window.draw_if_needed(|r| {
            r.render(&mut buf, w as usize);
        });
    }
    let Ok(dir) = std::env::var("FLOWY_RENDER_DIR") else {
        return;
    };
    std::fs::create_dir_all(&dir).unwrap();
    let raw = buf.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
    image::RgbImage::from_raw(w, h, raw)
        .unwrap()
        .save(std::path::Path::new(&dir).join(format!("{name}.png")))
        .unwrap();
}

const FAKE_PAIR: &str = "flowy-pair:v1:192.168.1.20:53211:0b2f7c1e-7a53-4f6e-9a41-0123456789ab:AbCdEfGhIjKlMnOpQrStUvWxYz0123456789_-AbCdE:12345678";

fn setup() -> (Rc<MinimalSoftwareWindow>, VisualHarness) {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(TestPlatform(window.clone()))).expect("platform");
    let ui = VisualHarness::new().expect("pencere");
    ui.show().expect("göster");
    ui.global::<Settings>().set_motion_level(0);
    ui.global::<SettingsState>().set_category(14);
    (window, ui)
}

fn adapters() -> ModelRc<AdapterRow> {
    model(vec![
        AdapterRow {
            name: "Ethernet 192.168.1.184".into(),
            address: "192.168.1.184".into(),
            selected: true,
        },
        AdapterRow {
            name: "Wi-Fi 192.168.1.23".into(),
            address: "192.168.1.23".into(),
            selected: false,
        },
    ])
}

fn publish(id: &str, name: &str, detail: &str, on: bool) -> PublishRow {
    PublishRow {
        id: id.into(),
        name: name.into(),
        detail: detail.into(),
        on,
    }
}

fn host(label: &str, level: i32, status: &str, busy: bool, confirm: bool) -> HostRow {
    HostRow {
        id: label.into(),
        label: label.into(),
        address: "192.168.1.20:53211".into(),
        status: status.into(),
        level,
        synced: "Son eşitleme: 2026-12-19 08:40".into(),
        tracks: "1.204 şarkı".into(),
        busy,
        confirm,
        now: "".into(),
        playing: false,
        can_control: false,
        unsent: "".into(),
        stranded: "".into(),
        discard_confirm: false,
        sync: SyncRow::default(),
    }
}

/// Beğeni eşitlemesinin soruları (`Bilgisayara ekle / Telefondan kaldır`, silme onayı).
fn sync_row(ghosts: &str, brake: &str, open: bool) -> SyncRow {
    let songs = |on: bool| -> slint::SharedString {
        if !on {
            return "".into();
        }
        (1..=30)
            .map(|n| format!("Örnek şarkı {n} — Örnek sanatçı"))
            .collect::<Vec<_>>()
            .join("\n")
            .into()
    };
    SyncRow {
        peer: "d1".into(),
        line: "Beğeniler ortak · Son eşitleme: 2026-12-19 08:40".into(),
        ghosts: ghosts.into(),
        ghost_songs: songs(!ghosts.is_empty()),
        ghost_open: open && !ghosts.is_empty(),
        brake: brake.into(),
        brake_songs: songs(!brake.is_empty()),
        brake_open: open && !brake.is_empty(),
        undo: "Son kaldırılan 3 beğeniyi geri al".into(),
        history: 3,
        history_line: "Gönderilecek 1.204 dinleme var".into(),
        clear: "“Salon-Dizüstü” dinleme geçmişini ve istatistiklerini temizledi. Burada da silinsin mi? Geri alınamaz.".into(),
        ..Default::default()
    }
}

fn qr() -> slint::Image {
    let buf = flowy_app::pages::devices::qr_image(FAKE_PAIR).expect("karekod");
    slint::Image::from_rgba8(buf)
}

fn sample_devices() -> ModelRc<DeviceRow> {
    model(vec![
        DeviceRow {
            id: "d1".into(),
            label: "Salon-Dizüstü".into(),
            seen: "Son görülme: 2026-12-19 08:12".into(),
            confirm: false,
            allow_control: true,
            allow_edit: true,
            now: "Pixel üzerinde çalıyor: Şarkı — Sanatçı".into(),
            playing: true,
            can_send: true,
            sync: sync_row(
                "",
                "“Pixel” 64 beğeniyi kaldırdı. Burada da kaldırılsın mı?",
                true,
            ),
        },
        DeviceRow {
            id: "d2".into(),
            label: "Ayşe’nin Bilgisayarı".into(),
            seen: "Henüz bağlanmadı".into(),
            confirm: true,
            allow_control: false,
            allow_edit: false,
            now: "".into(),
            playing: false,
            can_send: false,
            sync: SyncRow::default(),
        },
        // Eski eşleşme: geçmiş izni henüz sorulmadı.
        DeviceRow {
            id: "d3".into(),
            label: "Pixel".into(),
            seen: "Son görülme: 2026-12-19 08:12".into(),
            confirm: false,
            allow_control: true,
            allow_edit: true,
            now: "".into(),
            playing: false,
            can_send: false,
            sync: SyncRow {
                peer: "d3".into(),
                history: 1,
                ..Default::default()
            },
        },
    ])
}

fn fill_shared(d: &DevicesState<'_>) {
    d.set_adapters(adapters());
    d.set_roots(model(vec![
        publish("a", "Albümler", "1.204 şarkı", true),
        publish("b", "Harici disk (E:\\Müzik)", "310 şarkı", false),
    ]));
    d.set_playlists(model(vec![
        publish("1", "Yürüyüş listesi", "42 şarkı", true),
        publish("2", "Çalışırken", "18 şarkı", false),
    ]));
}

#[test]
fn devices_settings_render() {
    let (window, ui) = setup();
    ui.set_scene(12);
    let d = ui.global::<DevicesState>();

    // Kapalı (varsayılan).
    d.set_adapters(adapters());
    d.set_hosts(model(vec![]));
    for w in [1280, 640] {
        render(&window, w, 900, &format!("cihazlar-kapali-{w}"));
    }

    // Paylaşım açık ama ağ henüz gelmedi.
    d.set_share_waiting(true);
    d.set_share_status(
        "Paylaşım açık, ağ bekleniyor. Kayıtlı ağa (192.168.1.184) bağlanınca kendiliğinden başlar."
            .into(),
    );
    for w in [1280, 640] {
        render(&window, w, 900, &format!("cihazlar-ag-bekleniyor-{w}"));
    }
    d.set_share_waiting(false);

    // Açık + eşleşme paneli (karekod, metin, geri sayım) + eşleşmiş cihazlar + bağlı bilgisayar.
    d.set_share_on(true);
    d.set_share_status("Paylaşılıyor: 192.168.1.184:53211".into());
    d.set_share_level(2);
    fill_shared(&d);
    d.set_publish_likes(true);
    d.set_pairing_open(true);
    d.set_pair_qr(qr());
    d.set_pair_text(FAKE_PAIR.into());
    d.set_pair_left("1:47".into());
    d.set_devices(sample_devices());
    d.set_hosts(model(vec![
        HostRow {
            sync: sync_row(
                "Telefonda beğenili 30 şarkı bilgisayarda beğenili değil",
                "",
                true,
            ),
            ..host("Ofis-PC", 2, "Güncel", false, false)
        },
        host(
            "Eski-Laptop",
            3,
            "Ulaşılamıyor (kapalı ya da ağda değil). Son bilinen liste gösteriliyor.",
            false,
            false,
        ),
    ]));
    // 400 ve 360: telefon genişliği (eşitleme soruları, uzaktan kumanda düğmeleri).
    for w in [1280, 640, 400, 360] {
        let h = if w < 640 { 3900 } else { 2300 };
        render(&window, w, h, &format!("cihazlar-acik-eslesme-{w}"));
    }

    // Süresi dolan kod.
    d.set_pair_expired(true);
    d.set_pair_text("".into());
    d.set_pair_qr(slint::Image::default());
    for w in [1280, 640] {
        render(&window, w, 2300, &format!("cihazlar-kod-doldu-{w}"));
    }

    // Bağlanma akışı: bekliyor, hata, başarı.
    d.set_pairing_open(false);
    d.set_connect_state(1);
    d.set_connect_message(
        "Bağlanılıyor… Diğer bilgisayarda “İzin ver”e basılması bekleniyor (en fazla 1 dakika)."
            .into(),
    );
    d.set_hosts(model(vec![host("Ofis-PC", 1, "Yenileniyor…", true, false)]));
    for w in [1280, 640] {
        render(&window, w, 2000, &format!("cihazlar-baglan-bekliyor-{w}"));
    }
    d.set_connect_state(3);
    d.set_connect_message("Diğer bilgisayardaki kişi izin vermedi.".into());
    for w in [1280, 640] {
        render(&window, w, 2000, &format!("cihazlar-baglan-hata-{w}"));
    }
    d.set_connect_state(2);
    d.set_connect_message("Bağlandı. 1.204 şarkı eşitlendi.".into());
    d.set_hosts(model(vec![
        host("Ofis-PC", 2, "Güncel", false, false),
        host("Eski-Laptop", 4, "Erişim kaldırıldı. Yeniden bağlanmak için diğer bilgisayardan yeni bir eşleşme metni al.", false, true),
    ]));
    for w in [1280, 640] {
        render(&window, w, 2000, &format!("cihazlar-baglan-tamam-{w}"));
    }
}

#[test]
fn approval_dialog_renders() {
    let (window, ui) = setup();
    ui.set_scene(13);
    let d = ui.global::<DevicesState>();
    d.set_share_on(true);
    fill_shared(&d);
    d.set_approval_open(true);
    d.set_approval_label("Ayşe’nin Bilgisayarı — çok uzun bir cihaz adı denemesi ÇĞİÖŞÜ".into());
    d.set_approval_peer("192.168.1.57".into());
    for w in [1280, 640] {
        render(&window, w, 760, &format!("cihazlar-onay-{w}"));
    }
}

fn lan_row(i: i32, title: &str, artist: &str, dl: i32, p: f32) -> TrackRow {
    TrackRow {
        key: format!("lan:h_{i}").into(),
        number: i.to_string().into(),
        title: title.into(),
        artist: artist.into(),
        album: "Örnek albüm".into(),
        duration: "3:41".into(),
        dl,
        dl_progress: p,
        ..Default::default()
    }
}

#[test]
fn lan_library_renders() {
    let (window, ui) = setup();
    // Kartlar.
    ui.set_scene(14);
    let l = ui.global::<LibraryState>();
    l.set_filter(6);
    l.set_status(1);
    let card = |kind: &str, title: &str, sub: &str| CardItem {
        kind: kind.into(),
        id: format!("lan:{title}").into(),
        title: title.into(),
        subtitle: sub.into(),
        round: false,
        art: Default::default(),
        art_url: "".into(),
        pinned: false,
    };
    l.set_items(model(vec![
        card("lanhost", "Ofis-PC", "1.204 şarkı · Güncel"),
        card("lanlist", "Yürüyüş listesi", "Ofis-PC · 42 şarkı"),
        card("lanlikes", "Beğeniler", "Ofis-PC · 87 şarkı"),
        card(
            "lanhost",
            "Eski-Laptop",
            "310 şarkı · Eski liste (ulaşılamıyor olabilir)",
        ),
    ]));
    // 420: en dar pencerede (640) kenar çubuğu açıkken kalan sayfa genişliği.
    for w in [1280, 640, 420] {
        render(&window, w, 700, &format!("cihazlarimdan-kartlar-{w}"));
    }
    l.set_items(model(vec![]));
    l.set_status(3);
    for w in [1280, 640] {
        render(&window, w, 500, &format!("cihazlarimdan-bos-{w}"));
    }

    // Bilgisayarın şarkıları, bir indirme sürerken.
    ui.set_scene(9);
    let d = ui.global::<DetailState>();
    d.set_kind("lanhost".into());
    d.set_status(1);
    d.set_eyebrow("Cihazlarımdan".into());
    d.set_title("Ofis-PC".into());
    d.set_meta("1.204 şarkı · Son eşitleme: 2026-12-19 08:40".into());
    d.set_subtitle("Son yenileme tamamlanamadı; son bilinen liste gösteriliyor".into());
    d.set_tracks(model(vec![
        lan_row(1, "Gülümse", "Örnek Sanatçı", 2, 1.0),
        lan_row(2, "Mendil", "Örnek Sanatçı", 1, 0.42),
        lan_row(3, "Yanıyoruz", "Örnek Sanatçı", 0, 0.0),
        lan_row(4, "Kalbin bana kaldı", "Örnek Sanatçı", 4, 0.0),
    ]));
    d.set_selected(model(vec![false; 4]));
    for w in [1280, 640] {
        render(
            &window,
            w,
            700,
            &format!("cihazlarimdan-sarkilar-indirme-{w}"),
        );
    }
}
