//! Söz kartı: sözlerden 1–5 satır seçilir, kapak renginde Flowy biçimli bir kart olarak
//! kaydedilir (masaüstü), panoya görüntü olarak kopyalanır (masaüstü) ya da sistem paylaşım
//! sayfasıyla paylaşılır (Android); satırlar metin olarak da paylaşılabilir.
//!
//! Kart arayüzde (Slint) çizilir ve pencere görüntüsünden kesilir (yılın özeti kartı gibi):
//! uygulamada ayrıca yazı tipi gömülmez. Seçim, satır temizliği, yazı boyutu ve pano biçimi
//! burada, saf işlevlerdir (test edilir).

use std::cell::RefCell;

use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

/// Kartta en çok bu kadar satır.
pub const MAX_LINES: usize = 5;
/// Bir satırın karttaki en uzun hâli (karakter); fazlası "…" ile kısalır.
pub const MAX_LINE_CHARS: usize = 120;

/// Satırı kart/metin için temizler: görünmez/denetim karakterleri atılır, boşluklar teke
/// iner, uzunluk sınırlanır. Boş satır boş döner (seçilemez).
pub fn clean_line(s: &str) -> String {
    let safe = flowy_store::safe_text(s, MAX_LINE_CHARS * 4);
    let words: Vec<&str> = safe.split_whitespace().collect();
    let joined = words.join(" ");
    if joined.chars().count() <= MAX_LINE_CHARS {
        return joined;
    }
    let mut cut: String = joined.chars().take(MAX_LINE_CHARS - 1).collect();
    cut = cut.trim_end().to_string();
    cut.push('…');
    cut
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Toggle {
    Added,
    Removed,
    /// Beş satır zaten seçili.
    Full,
    /// Boş satır ya da sözlerde olmayan sıra.
    Ignored,
}

/// Seçili satırlar (sözlerdeki sırayla).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Selection {
    picked: Vec<usize>,
}

impl Selection {
    pub fn toggle(&mut self, i: usize, lines: &[String]) -> Toggle {
        if let Some(at) = self.picked.iter().position(|p| *p == i) {
            self.picked.remove(at);
            return Toggle::Removed;
        }
        if lines.get(i).is_none_or(|l| clean_line(l).is_empty()) {
            return Toggle::Ignored;
        }
        if self.picked.len() >= MAX_LINES {
            return Toggle::Full;
        }
        let at = self.picked.partition_point(|p| *p < i);
        self.picked.insert(at, i);
        Toggle::Added
    }

    pub fn count(&self) -> usize {
        self.picked.len()
    }

    pub fn clear(&mut self) {
        self.picked.clear();
    }

    /// Sözlerle hizalı işaretler (arayüzde seçili satırlar).
    pub fn marks(&self, total: usize) -> Vec<bool> {
        let mut v = vec![false; total];
        for p in &self.picked {
            if let Some(m) = v.get_mut(*p) {
                *m = true;
            }
        }
        v
    }

    /// Seçili satırların temiz hâli (sözlerdeki sırayla).
    pub fn lines(&self, lines: &[String]) -> Vec<String> {
        self.picked
            .iter()
            .filter_map(|p| lines.get(*p))
            .map(|l| clean_line(l))
            .filter(|l| !l.is_empty())
            .collect()
    }
}

/// Kart metninin yazı boyutu (mantıksal piksel): kısa ve az satır büyük, uzun ve çok satır
/// küçük yazılır; kart yüksekliği sabittir (4:5), metin taşmaz.
pub fn font_px(lines: &[String]) -> f32 {
    let longest = lines.iter().map(|l| l.chars().count()).max().unwrap_or(0);
    let total: usize = lines.iter().map(|l| l.chars().count()).sum();
    let by_width: f32 = match longest {
        0..=18 => 30.0,
        19..=28 => 26.0,
        29..=44 => 22.0,
        45..=70 => 19.0,
        _ => 16.0,
    };
    let by_amount: f32 = match (lines.len(), total) {
        (_, 0..=60) if lines.len() <= 2 => 30.0,
        (0..=3, 0..=140) => 26.0,
        (_, 0..=200) => 22.0,
        (_, 0..=320) => 19.0,
        _ => 16.0,
    };
    by_width.min(by_amount)
}

/// Satırların metin paylaşımı: tırnak içinde satırlar, altında şarkı ve sanatçı.
pub fn share_text(lines: &[String], title: &str, artist: &str) -> String {
    let body = lines.join("\n");
    let title = clean_line(title);
    let artist = clean_line(artist);
    let by = match (title.is_empty(), artist.is_empty()) {
        (false, false) => format!("{title} · {artist}"),
        (false, true) => title,
        (true, false) => artist,
        (true, true) => String::new(),
    };
    if by.is_empty() {
        format!("“{body}”")
    } else {
        format!("“{body}”\n— {by}")
    }
}

/// Windows panosu için `CF_DIB`: 40 baytlık BITMAPINFOHEADER + alttan üste BGRA satırlar.
/// Boyut tutarsızsa `None`.
pub fn dib(width: u32, height: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    let row = usize::try_from(width).ok()?.checked_mul(4)?;
    let size = row.checked_mul(usize::try_from(height).ok()?)?;
    if width == 0 || height == 0 || rgba.len() != size {
        return None;
    }
    let mut out = Vec::with_capacity(40 + size);
    out.extend_from_slice(&40u32.to_le_bytes()); // biSize
    out.extend_from_slice(&(width as i32).to_le_bytes()); // biWidth
    out.extend_from_slice(&(height as i32).to_le_bytes()); // biHeight (> 0: alttan üste)
    out.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    out.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    out.extend_from_slice(&0u32.to_le_bytes()); // biCompression = BI_RGB
    out.extend_from_slice(&(size as u32).to_le_bytes()); // biSizeImage
    out.extend_from_slice(&[0; 16]); // çözünürlük ve renk tablosu
    for y in (0..height as usize).rev() {
        for px in rgba[y * row..(y + 1) * row].as_chunks::<4>().0 {
            out.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
        }
    }
    Some(out)
}

/// Pencere görüntüsünden kartın bölgesini keser (mantıksal koordinatlar).
fn crop(window: &slint::Window, x: f32, y: f32, w: f32, h: f32) -> Option<image::RgbaImage> {
    let pixels = window.take_snapshot().ok()?;
    let scale = window.scale_factor();
    let units = |v: f32| (v * scale).round().max(0.0) as u32;
    let (x, y, w, h) = (units(x), units(y), units(w), units(h));
    if w == 0
        || h == 0
        || x.saturating_add(w) > pixels.width()
        || y.saturating_add(h) > pixels.height()
    {
        return None;
    }
    let mut card = image::RgbaImage::new(w, h);
    for (i, line) in card
        .as_flat_samples_mut()
        .samples
        .chunks_exact_mut((w * 4) as usize)
        .enumerate()
    {
        let start = ((y as usize + i) * pixels.width() as usize + x as usize) * 4;
        line.copy_from_slice(&pixels.as_bytes()[start..start + line.len()]);
    }
    Some(card)
}

#[derive(Default)]
struct State {
    /// Seçim başladığında okunan sözler (seçim sıraları bunlara göredir).
    lines: Vec<String>,
    selection: Selection,
    title: String,
    artist: String,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

/// Bildirim (her iş parçacığından; kabuğa postalanır).
fn toast(msg: &str) {
    let msg = msg.to_string();
    crate::bridge::post(move |sh| sh.show_toast(&msg));
}

fn publish(ui: &crate::AppWindow) {
    let c = ui.global::<crate::LyricCard>();
    STATE.with(|s| {
        let s = s.borrow();
        c.set_marks(ModelRc::new(VecModel::from(
            s.selection.marks(s.lines.len()),
        )));
        c.set_count(s.selection.count() as i32);
    });
}

/// Kartı bağlar.
pub fn install(ui: &crate::AppWindow) {
    let c = ui.global::<crate::LyricCard>();

    let weak = ui.as_weak();
    c.on_begin(move || {
        let Some(ui) = weak.upgrade() else { return };
        let n = ui.global::<crate::NowState>();
        let model = if n.get_lyrics_kind() == 1 {
            n.get_lines()
        } else {
            n.get_plain_lines()
        };
        let lines: Vec<String> = model.iter().map(|l| l.to_string()).collect();
        if lines.is_empty() {
            return;
        }
        let now = ui.global::<crate::AppState>().get_now();
        STATE.with(|s| {
            *s.borrow_mut() = State {
                lines,
                selection: Selection::default(),
                title: now.title.to_string(),
                artist: now.artist.to_string(),
            }
        });
        let c = ui.global::<crate::LyricCard>();
        c.set_open(false);
        c.set_selecting(true);
        publish(&ui);
    });

    let weak = ui.as_weak();
    c.on_toggle(move |i| {
        let Some(ui) = weak.upgrade() else { return };
        let Ok(i) = usize::try_from(i) else { return };
        let res = STATE.with(|s| {
            let mut s = s.borrow_mut();
            let State {
                lines, selection, ..
            } = &mut *s;
            selection.toggle(i, lines)
        });
        if res == Toggle::Full {
            toast(crate::i18n::t("Kartta en çok 5 satır olabilir"));
        }
        publish(&ui);
    });

    let weak = ui.as_weak();
    c.on_cancel(move || {
        let Some(ui) = weak.upgrade() else { return };
        STATE.with(|s| *s.borrow_mut() = State::default());
        let c = ui.global::<crate::LyricCard>();
        c.set_selecting(false);
        c.set_open(false);
        publish(&ui);
    });

    let weak = ui.as_weak();
    c.on_make(move || {
        let Some(ui) = weak.upgrade() else { return };
        let (lines, title, artist) = STATE.with(|s| {
            let s = s.borrow();
            (
                s.selection.lines(&s.lines),
                clean_line(&s.title),
                clean_line(&s.artist),
            )
        });
        if lines.is_empty() {
            return;
        }
        let c = ui.global::<crate::LyricCard>();
        c.set_font_size(font_px(&lines));
        c.set_lines(ModelRc::new(VecModel::from(
            lines
                .into_iter()
                .map(SharedString::from)
                .collect::<Vec<_>>(),
        )));
        c.set_title(title.into());
        c.set_artist(artist.into());
        c.set_open(true);
    });

    let weak = ui.as_weak();
    c.on_close(move || {
        if let Some(ui) = weak.upgrade() {
            ui.global::<crate::LyricCard>().set_open(false);
        }
    });

    let weak = ui.as_weak();
    c.on_share_text(move || {
        let Some(ui) = weak.upgrade() else { return };
        let c = ui.global::<crate::LyricCard>();
        let lines: Vec<String> = c.get_lines().iter().map(|l| l.to_string()).collect();
        let text = share_text(&lines, &c.get_title(), &c.get_artist());
        #[cfg(target_os = "android")]
        {
            std::thread::spawn(move || {
                if !crate::android_platform::share_text(&text) {
                    toast(crate::i18n::t("Paylaşım açılamadı"));
                }
            });
        }
        #[cfg(not(target_os = "android"))]
        if crate::pages::share::copy_text(&text) {
            toast(crate::i18n::t("Sözler kopyalandı"));
        } else {
            toast(crate::i18n::t("Sözler kopyalanamadı"));
        }
    });

    let weak = ui.as_weak();
    c.on_export(move |action, x, y, w, h| {
        let Some(ui) = weak.upgrade() else { return };
        let Some(card) = crop(ui.window(), x, y, w, h) else {
            toast(crate::i18n::t("Söz kartı oluşturulamadı"));
            return;
        };
        export(&ui, action, card);
    });
}

/// 0: kaydet (masaüstü), 1: görüntüyü panoya kopyala (masaüstü), 2: paylaş (Android).
fn export(ui: &crate::AppWindow, action: i32, card: image::RgbaImage) {
    match action {
        0 => {
            if !crate::window::save_png(
                ui.window(),
                crate::i18n::t("Söz kartını kaydet"),
                move |path| {
                    let Some(path) = path else { return };
                    let ok = card.save_with_format(path, image::ImageFormat::Png).is_ok();
                    toast(if ok {
                        crate::i18n::t("Söz kartı kaydedildi")
                    } else {
                        crate::i18n::t("Söz kartı kaydedilemedi")
                    });
                },
            ) {
                toast(crate::i18n::t("Kaydetme penceresi açılamadı"));
            }
        }
        1 => {
            let ok = copy_image(&card);
            toast(if ok {
                crate::i18n::t("Söz kartı panoya kopyalandı")
            } else {
                crate::i18n::t("Söz kartı kopyalanamadı")
            });
        }
        2 => share_image(card),
        _ => {}
    }
}

#[cfg(windows)]
fn copy_image(card: &image::RgbaImage) -> bool {
    dib(card.width(), card.height(), card.as_raw())
        .is_some_and(|bytes| crate::pages::share::copy_dib(&bytes))
}

#[cfg(not(windows))]
fn copy_image(_card: &image::RgbaImage) -> bool {
    false
}

/// Paylaşım klasöründe bu süreden eski kartlar silinir. Yeni kartlar kalır: alıcı uygulama
/// (hızlı ikinci paylaşımda bile) önceki kartı okumayı bitirebilir.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
const SHARE_KEEP: std::time::Duration = std::time::Duration::from_secs(60 * 60);

/// `dir` içindeki, `keep` süresinden eski sıradan dosyaları siler (alt klasör ve bağlantılara
/// dokunmaz). Silinen dosya sayısını döner.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn prune_old(dir: &std::path::Path, keep: std::time::Duration) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let now = std::time::SystemTime::now();
    let mut removed = 0;
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.file_type().is_file() {
            continue;
        }
        let old = meta
            .modified()
            .ok()
            .and_then(|m| now.duration_since(m).ok())
            .is_some_and(|age| age >= keep);
        if old && std::fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Android: kart uygulamanın önbellek klasöründeki `share/` altına yazılır (yalnız bu klasör
/// FileProvider ile paylaşılır), sonra sistem paylaşım sayfası açılır. Bir saatten eski kartlar
/// silinir.
#[cfg(target_os = "android")]
fn share_image(card: image::RgbaImage) {
    let Some(dir) = crate::android_platform::share_dir() else {
        toast(crate::i18n::t("Paylaşım açılamadı"));
        return;
    };
    std::thread::spawn(move || {
        prune_old(&dir, SHARE_KEEP);
        let path = dir.join(format!(
            "flowy-soz-{}.png",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0)
        ));
        let ok = std::fs::create_dir_all(&dir).is_ok()
            && card
                .save_with_format(&path, image::ImageFormat::Png)
                .is_ok()
            && crate::android_platform::share_image(&path);
        if !ok {
            toast(crate::i18n::t("Paylaşım açılamadı"));
        }
    });
}

#[cfg(not(target_os = "android"))]
fn share_image(_card: image::RgbaImage) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sharing_prunes_only_old_files() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.png"), b"x").unwrap();
        std::fs::create_dir(dir.path().join("alt")).unwrap();
        // Yeni kart kalır.
        assert_eq!(prune_old(dir.path(), SHARE_KEEP), 0);
        assert!(dir.path().join("a.png").exists());
        // Süresi geçen gider; klasörlere dokunulmaz.
        assert_eq!(prune_old(dir.path(), std::time::Duration::ZERO), 1);
        assert!(!dir.path().join("a.png").exists());
        assert!(dir.path().join("alt").is_dir());
        assert_eq!(prune_old(&dir.path().join("yok"), SHARE_KEEP), 0);
    }

    fn lines(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn one_to_five_non_empty_lines_are_picked_in_lyric_order() {
        let all = lines(&["bir", "", "üç", "dört", "beş", "altı", "yedi", "sekiz"]);
        let mut s = Selection::default();
        assert_eq!(s.toggle(4, &all), Toggle::Added);
        assert_eq!(s.toggle(0, &all), Toggle::Added);
        assert_eq!(s.toggle(1, &all), Toggle::Ignored, "empty line");
        assert_eq!(s.toggle(99, &all), Toggle::Ignored, "outside the lyrics");
        assert_eq!(s.toggle(2, &all), Toggle::Added);
        assert_eq!(s.toggle(3, &all), Toggle::Added);
        assert_eq!(s.toggle(5, &all), Toggle::Added);
        assert_eq!(s.toggle(6, &all), Toggle::Full);
        assert_eq!(s.count(), 5);
        assert_eq!(s.lines(&all), ["bir", "üç", "dört", "beş", "altı"]);
        assert_eq!(s.toggle(0, &all), Toggle::Removed);
        assert_eq!(s.toggle(6, &all), Toggle::Added);
        assert_eq!(
            s.marks(all.len()),
            [false, false, true, true, true, true, true, false]
        );
        s.clear();
        assert_eq!(s.count(), 0);
        assert!(s.lines(&all).is_empty());
    }

    #[test]
    fn lines_are_cleaned_and_bounded() {
        assert_eq!(clean_line("  a\u{202E}b \t  c  "), "ab c");
        assert_eq!(clean_line(" \u{200B} "), "");
        let long = "ş".repeat(300);
        let c = clean_line(&long);
        assert_eq!(c.chars().count(), MAX_LINE_CHARS);
        assert!(c.ends_with('…'));
    }

    #[test]
    fn the_font_shrinks_with_longer_and_more_lines() {
        let short = font_px(&lines(&["Kısa satır"]));
        let two = font_px(&lines(&["Biraz daha uzun bir satır", "ve ikincisi"]));
        let five = font_px(&lines(&[
            "Bu satır kartın genişliğine yakın uzunlukta",
            "ikinci satır da neredeyse aynı uzunlukta",
            "üçüncü satır kısa",
            "dördüncü satırda biraz daha fazla kelime var",
            "beşinci",
        ]));
        let a = "a".repeat(120);
        let huge = font_px(&lines(&[a.as_str(); 5]));
        assert_eq!(short, 30.0);
        assert!(short > two && two > five && five >= huge);
        assert_eq!(huge, 16.0);
        assert_eq!(font_px(&[]), 30.0);
    }

    #[test]
    fn text_share_quotes_the_lines_and_names_the_song() {
        let l = lines(&["bir", "iki"]);
        assert_eq!(
            share_text(&l, "Şarkı", "Sanatçı"),
            "“bir\niki”\n— Şarkı · Sanatçı"
        );
        assert_eq!(share_text(&l, "", ""), "“bir\niki”");
        assert_eq!(share_text(&l, "Şarkı", " "), "“bir\niki”\n— Şarkı");
    }

    #[test]
    fn the_clipboard_bitmap_is_bottom_up_bgra() {
        // 1×2: top red, bottom blue.
        let rgba = [255, 0, 0, 255, 0, 0, 255, 255];
        let d = dib(1, 2, &rgba).unwrap();
        assert_eq!(d.len(), 40 + 8);
        assert_eq!(&d[0..4], &40u32.to_le_bytes());
        assert_eq!(&d[4..8], &1i32.to_le_bytes());
        assert_eq!(&d[8..12], &2i32.to_le_bytes());
        assert_eq!(&d[14..16], &32u16.to_le_bytes());
        // First stored row is the bottom one (blue): BGRA 255,0,0.
        assert_eq!(&d[40..44], &[255, 0, 0, 255]);
        assert_eq!(&d[44..48], &[0, 0, 255, 255]);
        assert!(dib(2, 2, &rgba).is_none());
        assert!(dib(0, 0, &[]).is_none());
    }
}
