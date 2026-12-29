//! Söz kartı: sözlerden 1–5 satır seçilir ve paylaşım kartı sayfasında (`card_sheet`) açılır.
//! Kartın yerleşimi `cards::lyrics`'tedir; burada seçim, satır temizliği, şarkının o anki
//! kapağı, dalgası ve sözlerin şarkıdaki yeri toplanır.

use std::cell::RefCell;
use std::sync::Arc;

use slint::{ComponentHandle, Model, ModelRc, VecModel};

use crate::card_sheet::{self, CardSource, Spec, TextAction};
use crate::cards::color;
use crate::cards::draw::{Card, Cover, Format};
use crate::cards::fit::Measure;
use crate::cards::lyrics::{self, Look, Lyrics};
use crate::i18n::t;

/// Kartta en çok bu kadar satır.
pub const MAX_LINES: usize = 5;
/// Bir satırın karttaki en uzun hâli (karakter); fazlası "…" ile kısalır.
pub const MAX_LINE_CHARS: usize = 120;

/// Satırı kart/metin için temizler: görünmez/denetim karakterleri atılır, boşluklar teke
/// iner, uzunluk tam sözcükte sınırlanır. Boş satır boş döner (seçilemez).
pub fn clean_line(s: &str) -> String {
    let safe = flowy_store::safe_text(s, MAX_LINE_CHARS * 4);
    let words: Vec<&str> = safe.split_whitespace().collect();
    let joined = words.join(" ");
    crate::cards::fit::shorten(&joined, MAX_LINE_CHARS)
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

pub(crate) fn should_defer_lyrics_update(
    selection_or_sheet_open: bool,
    displayed_lyrics: bool,
    incoming_lyrics: bool,
) -> bool {
    selection_or_sheet_open && displayed_lyrics && incoming_lyrics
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

    /// Seçili satırların sözlerdeki sıraları.
    pub fn picked(&self) -> &[usize] {
        &self.picked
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

/// Kartın çizimi: veri sabittir, görünüm ve biçim sayfada değişir.
#[derive(Clone)]
struct LyricSource(Lyrics);

impl CardSource for LyricSource {
    fn card(&self, look: i32, format: Format, measure: &dyn Measure) -> Card {
        lyrics::card(&self.0, Look::from_index(look), format, measure)
    }
}

/// Seçim başladığında okunan şarkı: kart hazırlanırken şarkı değişse de karışmaz.
#[derive(Default)]
struct State {
    lines: Vec<String>,
    /// Satır başlangıçları (ms); düz sözde boş.
    starts: Vec<i32>,
    selection: Selection,
    title: String,
    artist: String,
    duration_ms: i32,
    cover: Option<slint::Image>,
    peaks: Vec<u8>,
    /// Şarkı anahtarı: geç gelen dalga başka şarkının kartına karışmaz.
    key: String,
}

/// Sayfada açık olan söz kartı: dalgası sonradan gelirse yerinde yenilenir.
struct Shown {
    key: String,
    data: Lyrics,
    source: Arc<dyn CardSource>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
    static SHOWN: RefCell<Option<Shown>> = const { RefCell::new(None) };
}

fn toast(msg: &str) {
    let msg = msg.to_string();
    crate::bridge::post(move |sh| sh.show_toast(&msg));
}

fn publish(ui: &crate::AppWindow) {
    let c = ui.global::<crate::LyricCard>();
    STATE.with_borrow(|s| {
        c.set_marks(ModelRc::new(VecModel::from(
            s.selection.marks(s.lines.len()),
        )));
        c.set_count(s.selection.count() as i32);
    });
}

fn look_names(data: &Lyrics) -> Vec<(i32, String)> {
    data.looks()
        .into_iter()
        .map(|l| {
            let name = match l {
                Look::Cover => t("Kapak"),
                Look::Words => t("Söz"),
                Look::Night => t("Gece"),
            };
            (l.index(), name.to_string())
        })
        .collect()
}

/// `key` şarkısının dalgası geldi: seçim sürüyorsa karta hazırdır, kart açıksa yenilenir.
#[doc(hidden)]
pub fn on_peaks(ui: &crate::AppWindow, key: &str, peaks: &[u8]) {
    STATE.with_borrow_mut(|s| {
        if s.key == key {
            s.peaks = peaks.to_vec();
        }
    });
    let updated = SHOWN.with_borrow_mut(|s| {
        let s = s.as_mut().filter(|s| s.key == key)?;
        s.data.peaks = peaks.to_vec();
        let source: Arc<dyn CardSource> = Arc::new(LyricSource(s.data.clone()));
        let old = std::mem::replace(&mut s.source, source.clone());
        Some((old, source, look_names(&s.data)))
    });
    if let Some((old, source, looks)) = updated {
        card_sheet::replace(ui, &old, source, looks);
    }
}

/// Kart sayfası kapandı: seçim de bitmişse beklenen dalga hesabı bırakılır.
pub(crate) fn sheet_closed() {
    SHOWN.set(None);
    crate::pages::controller::card_closed();
    release_wave();
}

/// Ne seçim ne açık kart varsa dalga artık beklenmez.
fn release_wave() {
    let picking = STATE.with_borrow(|s| !s.lines.is_empty());
    let shown = SHOWN.with_borrow(|s| s.as_ref().is_some_and(|s| card_sheet::is_open(&s.source)));
    if !picking && !shown {
        crate::pages::controller::with_pages(|p| p.card_wave_done());
    }
}

pub(crate) fn selection_or_sheet_open_for(key: &str) -> bool {
    let selecting = STATE.with_borrow(|s| s.key == key && !s.lines.is_empty());
    selecting
        || SHOWN.with_borrow(|s| {
            s.as_ref()
                .is_some_and(|shown| shown.key == key && card_sheet::is_open(&shown.source))
        })
}

fn begin(ui: &crate::AppWindow) {
    let n = ui.global::<crate::NowState>();
    let timed = n.get_lyrics_kind() == 1;
    let model = if timed {
        n.get_lines()
    } else {
        n.get_plain_lines()
    };
    let lines: Vec<String> = model.iter().map(|l| l.to_string()).collect();
    if lines.is_empty() {
        return;
    }
    let app = ui.global::<crate::AppState>();
    let now = app.get_now();
    // Büyük kapak yoksa çalar çubuğundaki küçüğü; o da yoksa kart kapaksız çizilir.
    let cover = if n.get_has_art() {
        Some(n.get_art())
    } else {
        app.get_has_cover().then(|| app.get_cover())
    };
    let starts = if timed {
        n.get_line_times().iter().collect()
    } else {
        Vec::new()
    };
    let key = now.track_key.to_string();
    STATE.with_borrow_mut(|s| {
        *s = State {
            lines,
            starts,
            title: now.title.to_string(),
            artist: now.artist.to_string(),
            duration_ms: now.duration_ms,
            cover,
            key: key.clone(),
            ..State::default()
        };
    });
    // Dalga seçim yapılırken okunur ya da hesaplanır; kart onu beklemez, gelince yenilenir.
    crate::pages::controller::with_pages(|p| p.card_wave_wanted(&key));
    ui.global::<crate::LyricCard>().set_selecting(true);
    publish(ui);
}

fn make(ui: &crate::AppWindow) {
    let data = STATE.with_borrow(|s| {
        let lines = s.selection.lines(&s.lines);
        if lines.is_empty() {
            return None;
        }
        let cover = s.cover.as_ref().and_then(|i| i.to_rgba8()).map(|px| Cover {
            width: px.width(),
            height: px.height(),
            rgba: px.as_bytes().to_vec(),
        });
        let seed = cover
            .as_ref()
            .and_then(|c| color::seed(&c.rgba, c.width as usize, c.height as usize));
        Some(Lyrics {
            lines,
            title: clean_line(&s.title),
            artist: clean_line(&s.artist),
            seed,
            // Rengi okunamayan (boş) görüntü kapak sayılmaz.
            cover: cover.filter(|_| seed.is_some()).map(Arc::new),
            peaks: s.peaks.clone(),
            moment: lyrics::moment(&s.starts, s.selection.picked(), s.duration_ms),
        })
    });
    let Some(data) = data else { return };
    let key = STATE.with_borrow(|s| s.key.clone());
    let source: Arc<dyn CardSource> = Arc::new(LyricSource(data.clone()));
    card_sheet::open(
        ui,
        Spec {
            kind: "lyrics",
            title: t("Söz kartı").to_string(),
            looks: look_names(&data),
            format: Format::Post,
            accent: color::on_surface(data.seed.as_ref(), card_sheet::SURFACE),
            text: Some(TextAction::text(share_text(
                &data.lines,
                &data.title,
                &data.artist,
            ))),
            file: card_sheet::file_stem("Flowy", &data.title),
            source: source.clone(),
        },
    );
    SHOWN.set(Some(Shown { key, data, source }));
}

/// Kartı bağlar.
pub fn install(ui: &crate::AppWindow) {
    let c = ui.global::<crate::LyricCard>();
    let weak = ui.as_weak();
    c.on_begin(move || {
        if let Some(ui) = weak.upgrade() {
            begin(&ui);
        }
    });
    let weak = ui.as_weak();
    c.on_make(move || {
        if let Some(ui) = weak.upgrade() {
            make(&ui);
        }
    });
    let weak = ui.as_weak();
    c.on_toggle(move |i| {
        let Some(ui) = weak.upgrade() else { return };
        let Ok(i) = usize::try_from(i) else { return };
        let res = STATE.with_borrow_mut(|s| s.selection.toggle(i, &s.lines));
        if res == Toggle::Full {
            toast(t("Kartta en çok 5 satır olabilir"));
        }
        publish(&ui);
    });
    let weak = ui.as_weak();
    c.on_cancel(move || {
        let Some(ui) = weak.upgrade() else { return };
        STATE.set(State::default());
        release_wave();
        ui.global::<crate::LyricCard>().set_selecting(false);
        publish(&ui);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn lyrics_updates_are_deferred_only_after_display_while_selecting_or_showing_a_card() {
        assert!(should_defer_lyrics_update(true, true, true));
        assert!(!should_defer_lyrics_update(true, false, true));
        assert!(!should_defer_lyrics_update(false, true, true));
        assert!(!should_defer_lyrics_update(true, true, false));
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
