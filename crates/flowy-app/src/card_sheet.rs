//! Paylaşım kartı sayfası: önizleme, görünüm ve biçim seçimi, kaydetme, kopyalama, paylaşma.
//! Kart türünden bağımsızdır; tür kendi çizimini [`CardSource`] ile verir.
//!
//! Bütün çizim ve PNG yazımı kart iş parçacığındadır (`cards::paint`), arayüz beklemez. Yeni bir
//! seçim önceki çizimi geçersiz kılar: sıradaki eski istekler çizilmeden atlanır.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crossbeam_channel::Sender;
use slint::{ComponentHandle, Image, ModelRc, Timer, TimerMode, VecModel};

use crate::cards::color::Rgb;
use crate::cards::draw::{Card, EXPORT_SCALE, Format, WIDTH};
use crate::cards::fit::Measure;
use crate::cards::paint;
use crate::i18n::t;
use crate::{AppState, AppWindow, CardLook, CardSheet, StoreJob, warn};

/// Kart türü başına son görünüm ve biçim (`{"lyrics": [görünüm, biçim]}`).
const CHOICES_KEY: &str = "ui.card_choices";
/// Dışa aktarma bundan kısa sürerse "Hazırlanıyor" gösterilmez.
const BUSY_AFTER: Duration = Duration::from_millis(200);
/// Küçük resmin görünen genişliği (geniş panelde; telefonda biraz daha dar gösterilir).
const THUMB_W: f32 = 72.0;

pub trait CardSource: Send + Sync {
    fn card(&self, look: i32, format: Format, measure: &dyn Measure) -> Card;
}

/// Açılacak kart.
pub struct Spec {
    /// Seçimin hatırlandığı tür.
    pub kind: &'static str,
    pub title: String,
    /// Görünümler: numara ve ad. Tekse seçici çizilmez.
    pub looks: Vec<(i32, String)>,
    /// Bu tür ilk kez açılırken seçili biçim.
    pub format: Format,
    pub accent: Rgb,
    pub source: Arc<dyn CardSource>,
    pub text: Option<TextAction>,
    /// Dosya adının başı (uzantısız).
    pub file: String,
}

/// Sayfanın zemini (`Tone.surface`); seçim rengi ona karşı okunur kılınır.
pub const SURFACE: Rgb = [0x1c, 0x1d, 0x23];

/// Metin eylemi: düğmenin adı, kopyalanan metin ve bildirimler.
pub struct TextAction {
    pub label: String,
    pub text: String,
    pub done: &'static str,
    pub failed: &'static str,
}

impl TextAction {
    pub fn text(text: String) -> TextAction {
        TextAction {
            label: t("Metni kopyala").to_string(),
            text,
            done: t("Metin kopyalandı"),
            failed: t("Metin kopyalanamadı"),
        }
    }

    pub fn link(url: String) -> TextAction {
        TextAction {
            label: t("Bağlantıyı kopyala").to_string(),
            text: url,
            done: t("Bağlantı kopyalandı"),
            failed: t("Bağlantı kopyalanamadı"),
        }
    }
}

struct Open {
    spec: Spec,
    look: i32,
    format: Format,
    /// Önizlemenin görünen genişliği (mantıksal piksel).
    preview_w: f32,
}

#[derive(Default)]
struct State {
    open: Option<Open>,
    choices: HashMap<String, (i32, i32)>,
    tx: Option<Sender<StoreJob>>,
    /// 200 ms sonra "Hazırlanıyor" yazan zamanlayıcı.
    busy: Option<Timer>,
    exporting: bool,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

/// Son istenen önizleme; iş parçacığı eskimiş isteği çizmeden atlar.
static PREVIEW: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Export {
    Save,
    CopyImage,
    Share,
}

/// Bildirim (her iş parçacığından; kabuğa postalanır).
fn toast(msg: &str) {
    let msg = msg.to_string();
    crate::bridge::post(move |sh| sh.show_toast(&msg));
}

fn to_image(img: &image::RgbaImage) -> Image {
    paint::to_image(img)
}

pub fn install(ui: &AppWindow, tx: &Sender<StoreJob>) {
    STATE.with_borrow_mut(|s| s.tx = Some(tx.clone()));
    let _ = tx.send(Box::new(|store| {
        if let Some(saved) = store.get::<HashMap<String, (i32, i32)>>(CHOICES_KEY) {
            let _ = slint::invoke_from_event_loop(move || {
                STATE.with_borrow_mut(|s| {
                    // Bu arada yapılmış seçim kayıtlıdan yenidir.
                    for (kind, choice) in saved {
                        s.choices.entry(kind).or_insert(choice);
                    }
                });
            });
        }
    }));
    let c = ui.global::<CardSheet>();
    let with = |weak: slint::Weak<AppWindow>, f: fn(&AppWindow)| {
        move || {
            if let Some(ui) = weak.upgrade() {
                f(&ui);
            }
        }
    };
    c.on_close(with(ui.as_weak(), close));
    c.on_save(with(ui.as_weak(), |ui| export(ui, Export::Save)));
    c.on_copy_image(with(ui.as_weak(), |ui| export(ui, Export::CopyImage)));
    c.on_share(with(ui.as_weak(), |ui| export(ui, Export::Share)));
    c.on_copy_text(|| {
        let text = STATE.with_borrow(|s| {
            let a = s.open.as_ref()?.spec.text.as_ref()?;
            Some((a.text.clone(), a.done, a.failed))
        });
        if let Some((text, done, failed)) = text {
            toast(if crate::pages::share::copy_text(&text) {
                done
            } else {
                failed
            });
        }
    });
    let weak = ui.as_weak();
    c.on_choose_look(move |look| choose(&weak, |o| o.look = look));
    let weak = ui.as_weak();
    c.on_choose_format(move |f| choose(&weak, |o| o.format = Format::from_index(f)));
    let weak = ui.as_weak();
    c.on_preview_width(move |w| {
        let changed = STATE.with_borrow_mut(|s| {
            let Some(o) = &mut s.open else { return false };
            let changed = (o.preview_w - w).abs() > 0.5;
            o.preview_w = w;
            changed
        });
        if changed && let Some(ui) = weak.upgrade() {
            draw_preview(&ui);
        }
    });
}

/// Sayfayı açar; türün son görünümü ve biçimi seçili gelir.
pub fn open(ui: &AppWindow, spec: Spec) {
    let Some(first) = spec.looks.first().map(|l| l.0) else {
        return;
    };
    let c = ui.global::<CardSheet>();
    c.set_title(spec.title.as_str().into());
    let [r, g, b] = spec.accent;
    c.set_accent(slint::Color::from_rgb_u8(r, g, b));
    let action = spec.text.as_ref().map(|a| a.label.as_str());
    c.set_text_action(action.unwrap_or_default().into());
    c.set_looks(ModelRc::new(VecModel::from(empty_looks(&spec.looks))));
    c.set_busy(false);
    c.set_preview_a(Image::default());
    c.set_preview_b(Image::default());
    let (look, format) = STATE.with_borrow_mut(|s| {
        let (look, format) = s
            .choices
            .get(spec.kind)
            .copied()
            .unwrap_or((first, spec.format.index()));
        let look = if spec.looks.iter().any(|l| l.0 == look) {
            look
        } else {
            first
        };
        let format = Format::from_index(format);
        s.exporting = false;
        s.busy = None;
        s.open = Some(Open {
            spec,
            look,
            format,
            preview_w: 0.0,
        });
        (look, format)
    });
    c.set_look(look);
    c.set_format(format.index());
    // Önizleme, sayfa kurulup genişliğini bildirince çizilir.
    c.set_open(true);
    draw_thumbs(ui);
}

/// Açık kartın verisi tamamlandı (ör. dalga sonradan geldi): önizleme ve küçük resimler
/// kendiliğinden yenilenir, seçili görünüm ve biçim kalır. `old` artık açık değilse bir şey olmaz.
pub fn replace(
    ui: &AppWindow,
    old: &Arc<dyn CardSource>,
    source: Arc<dyn CardSource>,
    looks: Vec<(i32, String)>,
) {
    let changed = STATE.with_borrow_mut(|s| {
        let o = s
            .open
            .as_mut()
            .filter(|o| Arc::ptr_eq(&o.spec.source, old))?;
        o.spec.source = source;
        let changed = o.spec.looks != looks;
        o.spec.looks = looks.clone();
        Some(changed)
    });
    let Some(changed) = changed else { return };
    if changed {
        ui.global::<CardSheet>()
            .set_looks(ModelRc::new(VecModel::from(empty_looks(&looks))));
    }
    draw_preview(ui);
    draw_thumbs(ui);
}

/// Bu kaynak hâlâ sayfada mı.
pub fn is_open(source: &Arc<dyn CardSource>) -> bool {
    STATE.with_borrow(|s| {
        s.open
            .as_ref()
            .is_some_and(|o| Arc::ptr_eq(&o.spec.source, source))
    })
}

fn empty_looks(looks: &[(i32, String)]) -> Vec<CardLook> {
    looks
        .iter()
        .map(|(id, name)| CardLook {
            id: *id,
            name: name.as_str().into(),
            thumb: Image::default(),
        })
        .collect()
}

fn close(ui: &AppWindow) {
    PREVIEW.fetch_add(1, Ordering::Relaxed);
    STATE.with_borrow_mut(|s| {
        s.open = None;
        s.busy = None;
    });
    let c = ui.global::<CardSheet>();
    c.set_open(false);
    c.set_preview_a(Image::default());
    c.set_preview_b(Image::default());
    c.set_looks(ModelRc::default());
    ui.global::<AppState>().invoke_restore_focus();
    crate::lyric_card::sheet_closed();
}

fn choose(weak: &slint::Weak<AppWindow>, change: impl FnOnce(&mut Open)) {
    let Some(ui) = weak.upgrade() else { return };
    let picked = STATE.with_borrow_mut(|s| {
        let o = s.open.as_mut()?;
        let before = (o.look, o.format);
        change(o);
        let after = (o.look, o.format);
        if before == after {
            return None;
        }
        let kind = o.spec.kind.to_string();
        s.choices.insert(kind, (after.0, after.1.index()));
        if let Some(tx) = &s.tx {
            let all = s.choices.clone();
            let _ = tx.send(Box::new(move |store| {
                if let Err(e) = store.set(CHOICES_KEY, &all) {
                    warn(format!("kart seçimi kaydedilemedi: {e:#}"));
                }
            }));
        }
        Some(after)
    });
    let Some((look, format)) = picked else { return };
    let c = ui.global::<CardSheet>();
    c.set_look(look);
    c.set_format(format.index());
    draw_preview(&ui);
}

/// Açık kartın çizim girdisi.
fn current() -> Option<(Arc<dyn CardSource>, i32, Format, f32)> {
    STATE.with_borrow(|s| {
        let o = s.open.as_ref()?;
        Some((o.spec.source.clone(), o.look, o.format, o.preview_w))
    })
}

/// Önizlemeyi ekrandaki tam piksel boyunda çizer (küçültülmüş görüntü ince çizgileri bozar).
fn draw_preview(ui: &AppWindow) {
    let Some((source, look, format, width)) = current().filter(|c| c.3 > 0.0) else {
        return;
    };
    let ticket = PREVIEW.fetch_add(1, Ordering::Relaxed) + 1;
    let scale = width * ui.window().scale_factor() / WIDTH;
    let weak = ui.as_weak();
    paint::submit(move |painter| {
        let stale = || PREVIEW.load(Ordering::Relaxed) != ticket;
        if stale() {
            return;
        }
        let img = painter.and_then(|p| p.paint(&source.card(look, format, p), scale));
        let _ = weak.upgrade_in_event_loop(move |ui| {
            if PREVIEW.load(Ordering::Relaxed) != ticket {
                return;
            }
            let Some(img) = img else {
                return toast(t("Kart hazırlanamadı. Yeniden dene."));
            };
            // Eski kart solar, yenisi belirir; ilk kart doğrudan gelir.
            let c = ui.global::<CardSheet>();
            let show_b = !c.get_preview_show_b();
            if show_b {
                c.set_preview_b(to_image(&img));
            } else {
                c.set_preview_a(to_image(&img));
            }
            c.set_preview_show_b(show_b);
        });
    });
}

/// Görünüm seçicideki küçük resimler: kartın kendisi, gönderi biçiminde.
fn draw_thumbs(ui: &AppWindow) {
    let looks = STATE.with_borrow(|s| {
        let o = s.open.as_ref()?;
        (o.spec.looks.len() > 1).then(|| (o.spec.source.clone(), o.spec.looks.clone()))
    });
    let Some((source, looks)) = looks else { return };
    let scale = THUMB_W * ui.window().scale_factor() / WIDTH;
    for (row, (id, _)) in looks.into_iter().enumerate() {
        let (source, weak) = (source.clone(), ui.as_weak());
        paint::submit(move |painter| {
            let img = painter.and_then(|p| p.paint(&source.card(id, Format::Post, p), scale));
            let Some(img) = img else { return };
            let _ = weak.upgrade_in_event_loop(move |ui| {
                use slint::Model;
                // Sayfa bu arada kapanıp başka kartla açılmış olabilir.
                let same = STATE.with_borrow(|s| {
                    s.open
                        .as_ref()
                        .is_some_and(|o| Arc::ptr_eq(&o.spec.source, &source))
                });
                let looks = ui.global::<CardSheet>().get_looks();
                if same
                    && let Some(mut l) = looks.row_data(row)
                    && l.id == id
                {
                    l.thumb = to_image(&img);
                    looks.set_row_data(row, l);
                }
            });
        });
    }
}

/// Kartı 1080 piksel genişlikte çizip istenen yere verir.
fn export(ui: &AppWindow, action: Export) {
    let Some((source, look, format, _)) = current() else {
        return;
    };
    let file = STATE.with_borrow_mut(|s| {
        if std::mem::replace(&mut s.exporting, true) {
            return None;
        }
        let weak = ui.as_weak();
        let timer = Timer::default();
        timer.start(TimerMode::SingleShot, BUSY_AFTER, move || {
            if let Some(ui) = weak.upgrade() {
                ui.global::<CardSheet>().set_busy(true);
            }
        });
        s.busy = Some(timer);
        s.open.as_ref().map(|o| o.spec.file.clone())
    });
    // Süren bir dışa aktarma varken ikinci dokunuş yok sayılır.
    let Some(file) = file else { return };
    let weak = ui.as_weak();
    let sent = paint::submit(move |painter| {
        let img = painter.and_then(|p| p.paint(&source.card(look, format, p), EXPORT_SCALE));
        let Some(img) = img else {
            finish(weak);
            return toast(t("Kart hazırlanamadı. Yeniden dene."));
        };
        deliver(weak, action, img, &file);
    });
    if !sent {
        done(ui);
        toast(t("Kart hazırlanamadı. Yeniden dene."));
    }
}

fn done(ui: &AppWindow) {
    STATE.with_borrow_mut(|s| {
        s.exporting = false;
        s.busy = None;
    });
    ui.global::<CardSheet>().set_busy(false);
}

/// Dışa aktarma bitti (kart iş parçacığından).
fn finish(weak: slint::Weak<AppWindow>) {
    let _ = weak.upgrade_in_event_loop(|ui| done(&ui));
}

#[cfg(not(target_os = "android"))]
fn deliver(weak: slint::Weak<AppWindow>, action: Export, img: image::RgbaImage, file: &str) {
    match action {
        Export::Save | Export::Share => {
            let name = format!("{file}.png");
            let _ = weak.upgrade_in_event_loop(move |ui| {
                done(&ui);
                let opened = crate::window::save_png_as(
                    ui.window(),
                    t("Kartı kaydet"),
                    &name,
                    move |path| {
                        let Some(path) = path else { return };
                        let ok = img.save_with_format(path, image::ImageFormat::Png).is_ok();
                        toast(if ok {
                            t("Kart kaydedildi")
                        } else {
                            t("Kart kaydedilemedi")
                        });
                    },
                );
                if !opened {
                    toast(t("Kaydetme penceresi açılamadı"));
                }
            });
        }
        Export::CopyImage => {
            let bytes = crate::lyric_card::dib(img.width(), img.height(), img.as_raw());
            let _ = weak.upgrade_in_event_loop(move |ui| {
                done(&ui);
                toast(if bytes.is_some_and(|b| copy_dib(&b)) {
                    t("Görüntü kopyalandı")
                } else {
                    t("Görüntü kopyalanamadı")
                });
            });
        }
    }
}

#[cfg(windows)]
fn copy_dib(bytes: &[u8]) -> bool {
    crate::pages::share::copy_dib(bytes)
}

#[cfg(target_os = "linux")]
fn copy_dib(bytes: &[u8]) -> bool {
    crate::linux_desktop::copy_dib(bytes)
}

#[cfg(not(any(windows, target_os = "android", target_os = "linux")))]
fn copy_dib(_bytes: &[u8]) -> bool {
    false
}

/// Paylaşım klasöründe bu süreden eski kartlar silinir. Yeni kartlar kalır: alıcı uygulama
/// (hızlı ikinci paylaşımda bile) önceki kartı okumayı bitirebilir.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
const SHARE_KEEP: Duration = Duration::from_secs(60 * 60);

/// `dir` içindeki, `keep` süresinden eski sıradan dosyaları siler (alt klasör ve bağlantılara
/// dokunmaz). Silinen dosya sayısını döner.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn prune_old(dir: &std::path::Path, keep: Duration) -> usize {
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

/// Android: kart uygulama önbelleğindeki `share/` klasörüne yazılır, oradan sistem paylaşım
/// sayfasına (FileProvider yalnız bu klasörü açar) ya da galeriye (MediaStore) verilir.
#[cfg(target_os = "android")]
fn deliver(weak: slint::Weak<AppWindow>, action: Export, img: image::RgbaImage, file: &str) {
    let written = crate::android_platform::share_dir().and_then(|dir| {
        prune_old(&dir, SHARE_KEEP);
        std::fs::create_dir_all(&dir).ok()?;
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let path = dir.join(format!("{file}-{stamp}.png"));
        img.save_with_format(&path, image::ImageFormat::Png).ok()?;
        Some(path)
    });
    let ok = |f: fn(&std::path::Path) -> bool| written.as_deref().is_some_and(f);
    match action {
        Export::Save => {
            let saved = ok(crate::android_platform::save_image);
            // Galeriye kopyalandı: önbellekteki dosya artık gerekmez.
            if saved && let Some(p) = &written {
                let _ = std::fs::remove_file(p);
            }
            toast(if saved {
                t("Galeriye kaydedildi")
            } else {
                t("Kart kaydedilemedi. Depolama iznini denetle.")
            });
        }
        Export::Share | Export::CopyImage => {
            if !ok(crate::android_platform::share_image) {
                toast(t("Paylaşım açılamadı"));
            }
        }
    }
    finish(weak);
}

/// Dosya adında güvenli kısım: harf, rakam ve tire; en çok 40 karakter.
pub fn file_stem(prefix: &str, name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if c.is_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
        if out.chars().count() >= 40 {
            break;
        }
    }
    let out = out.trim_matches('-');
    if out.is_empty() {
        prefix.to_string()
    } else {
        format!("{prefix}-{out}")
    }
}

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
        assert_eq!(prune_old(dir.path(), Duration::ZERO), 1);
        assert!(!dir.path().join("a.png").exists());
        assert!(dir.path().join("alt").is_dir());
        assert_eq!(prune_old(&dir.path().join("yok"), SHARE_KEEP), 0);
    }

    #[test]
    fn file_names_are_safe_on_every_system() {
        assert_eq!(file_stem("Flowy-soz", "Cam Kenarı"), "Flowy-soz-Cam-Kenarı");
        assert_eq!(
            file_stem("Flowy-soz", "a/b\\c:d*?\"<>|"),
            "Flowy-soz-a-b-c-d"
        );
        assert_eq!(file_stem("Flowy-soz", "../../etc"), "Flowy-soz-etc");
        assert_eq!(file_stem("Flowy-soz", " … "), "Flowy-soz");
        assert!(file_stem("Flowy-soz", &"ş".repeat(300)).chars().count() <= 50);
    }
}
