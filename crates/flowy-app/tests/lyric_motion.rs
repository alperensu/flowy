//! Uydurma sözler, başsız çizim ve denetimli saat. İstenirse kareleri PNG olarak yaz.
#![cfg(visual_harness)]

use std::{rc::Rc, time::Duration};

use flowy_app::pages::controller::{lyric_prefix, lyric_slice};
use i_slint_backend_testing::{ElementHandle, mock_elapsed_time};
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

struct Rig {
    ui: VisualHarness,
    window: Rc<MinimalSoftwareWindow>,
}

impl Rig {
    fn frame(&self, ms: u64, name: &str) {
        mock_elapsed_time(Duration::from_millis(ms));
        let size = self.window.size();
        let mut buf = vec![Rgb8Pixel::default(); (size.width * size.height) as usize];
        self.window.request_redraw();
        self.window.draw_if_needed(|r| {
            r.render(&mut buf, size.width as usize);
        });
        if let Some(dir) = std::env::var_os("FLOWY_SOZ_DIR").filter(|_| !name.is_empty()) {
            let dir = std::path::PathBuf::from(dir);
            std::fs::create_dir_all(&dir).unwrap();
            let raw = buf.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
            image::RgbImage::from_raw(size.width, size.height, raw)
                .unwrap()
                .save(dir.join(format!("{name}.png")))
                .unwrap();
        }
    }

    fn line(&self, text: &str) {
        let n = self.ui.global::<NowState>();
        n.set_lyrics_kind(1);
        n.set_lines(ModelRc::new(VecModel::from(vec![text.into()])));
        n.set_line_times(ModelRc::new(VecModel::from(vec![1000])));
        n.set_current(0);
        n.set_word_timed(true);
        self.frame(0, "");
        self.frame(500, "");
    }

    fn seek(&self, ms: i32) {
        self.ui.global::<AppState>().set_position_ms(ms);
        self.frame(0, "");
    }

    fn dot_width(&self, id: &str) -> f32 {
        ElementHandle::find_by_element_id(&self.ui, &format!("KaraokeText::{id}"))
            .map(|h| h.size().width)
            .sum()
    }

    // Kelimenin dolu kısmının genişliği ve satırına göre yükselişi. Genişliği sıfır olan
    // parça gizlidir, arama onu bulmaz.
    fn word(&self) -> (f32, f32) {
        let rows: Vec<f32> = ElementHandle::find_by_element_type_name(&self.ui, "TimedRow")
            .map(|h| h.absolute_position().y)
            .collect();
        let mut filled = 0.0;
        let mut lift: f32 = 0.0;
        for part in ElementHandle::find_by_element_id(&self.ui, "TimedRow::filled") {
            filled += part.size().width;
            let y = part.absolute_position().y;
            lift = rows
                .iter()
                .map(|row| row - y)
                .min_by(|a, b| a.abs().total_cmp(&b.abs()))
                .map_or(lift, |rise| lift.max(rise));
        }
        (filled, lift)
    }

    fn dots(&self, label: &str) {
        let n = self.ui.global::<NowState>();
        let app = self.ui.global::<AppState>();
        let settings = self.ui.global::<Settings>();
        self.line("…");
        n.set_word_timed(false);
        n.set_gap(LyricGap {
            start_ms: 1000,
            end_ms: 7000,
            shrink_ms: 6400,
            empty: true,
        });
        self.seek(1000);
        let height = || {
            ElementHandle::find_by_element_type_name(&self.ui, "KaraokeText")
                .next()
                .unwrap()
                .size()
                .height
        };
        let initial = height();
        assert_eq!(self.dot_width("dot-ink"), 0.0);
        let full = self.dot_width("dot");
        assert!(full > 0.0);
        for (i, ms) in [1000, 2000, 3500, 5500, 6400, 6700, 7000]
            .into_iter()
            .enumerate()
        {
            self.seek(ms);
            self.frame(0, &format!("{label}-ara-{i:02}"));
            assert_eq!(height(), initial);
        }
        assert_eq!(self.dot_width("dot"), 0.0);
        self.seek(6700);
        assert_eq!(self.dot_width("dot"), full / 2.0);
        assert!(self.dot_width("dot-ink") > full / 3.0);
        settings.set_motion_level(0);
        self.frame(0, "");
        assert_eq!(self.dot_width("dot"), 0.0);
        settings.set_motion_level(2);
        let mut now = app.get_now();
        now.playing = false;
        app.set_now(now.clone());
        self.frame(0, "");
        assert_eq!(self.dot_width("dot"), 0.0);
        now.playing = true;
        app.set_now(now);
        self.ui.global::<LyricCard>().set_selecting(true);
        self.frame(0, "");
        assert_eq!(self.dot_width("dot"), 0.0);
        self.ui.global::<LyricCard>().set_selecting(false);
        n.set_gap(Default::default());
        self.frame(0, "");
        assert_eq!(height(), initial);
    }
}

#[test]
fn lyric_motion() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(TestPlatform(window.clone()))).unwrap();
    let ui = VisualHarness::new().unwrap();
    slint::select_bundled_translation("tr").unwrap();
    ui.show().unwrap();
    let rig = Rig { ui, window };
    rig.ui.set_scene(23);
    let app = rig.ui.global::<AppState>();
    let mut now = app.get_now();
    now.has_track = true;
    now.playing = true;
    now.duration_ms = 30000;
    app.set_now(now);
    let n = rig.ui.global::<NowState>();
    n.on_lyric_slice(lyric_slice);
    n.on_lyric_prefix(lyric_prefix);
    let settings = rig.ui.global::<Settings>();
    settings.set_motion_level(2);
    for (label, w, h) in [("masaustu", 1000, 720), ("telefon", 390, 844)] {
        rig.window.set_size(PhysicalSize::new(w, h));
        rig.ui.set_lyrics_large(w > 500);
        settings.set_lyric_scale(1.2);
        for (language, text, word) in [
            (
                "tr",
                "İnce bir ışık usulca şehrin kıyısına düşüyor",
                "kıyısına",
            ),
            ("ja", "夜の窓にひかりが浮かぶ静かな街の向こうへ", "静かな街"),
        ] {
            let first = text.split_once(word).unwrap().0.chars().count() as i32;
            let last = first + word.chars().count() as i32;
            n.set_beat(LyricBeat {
                first,
                last,
                start_ms: 1000,
                end_ms: 2000,
            });
            rig.line(text);
            rig.seek(1000);
            assert_eq!(rig.word(), (0.0, 0.0));
            rig.frame(0, &format!("{label}-{language}-00"));
            // Etkin kelimenin altındaki son satır henüz söylenmedi: hiçbir harfi boyanmaz.
            if language == "tr" {
                let rows = ElementHandle::find_by_element_type_name(&rig.ui, "TimedRow")
                    .map(|h| h.absolute_position().y);
                let last = rows.fold(0.0, f32::max);
                let sung: Vec<f32> = ElementHandle::find_by_element_id(&rig.ui, "TimedRow::sung")
                    .map(|h| h.absolute_position().y)
                    .collect();
                assert!(
                    !sung.is_empty() && sung.iter().all(|y| *y < last),
                    "{label}"
                );
            }
            rig.seek(1500);
            let (middle, rise) = rig.word();
            assert!(middle > 0.0 && rise > 0.0);
            rig.frame(0, &format!("{label}-{language}-01-orta"));
            rig.seek(1100);
            assert!(rig.word().0 < middle);
            rig.frame(0, &format!("{label}-{language}-02-atla"));
            app.set_position_ms(1350);
            rig.frame(0, "");
            let start = rig.word().0;
            rig.frame(125, &format!("{label}-{language}-03"));
            assert!(rig.word().0 > start);
            rig.frame(125, &format!("{label}-{language}-04"));
            let end = rig.word().0;
            assert!(end >= middle);
            rig.seek(2000);
            assert!(rig.word().0 > end);
            assert!(rig.word().1.abs() < 0.001);
            rig.frame(0, &format!("{label}-{language}-05"));
            rig.seek(1500);
            settings.set_motion_level(0);
            rig.frame(0, &format!("{label}-{language}-06-kapali"));
            assert_eq!(rig.word(), (0.0, 0.0));
            settings.set_motion_level(2);
        }
        rig.dots(label);
    }
}
