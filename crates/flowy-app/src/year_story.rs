//! Yılın özeti hikâyesinin akışı: slaytları kart iş parçacığında hazırlatır, saati ilerletir ve
//! yalnız kıpırdayan öğeleri yeniler. Veriyi `pages/controller/cards_ctl.rs` toplar, yerleşim
//! `cards::story`'dedir, arayüz `ui/pages/year_story.slint`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use slint::{
    Color, ComponentHandle, Global, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel,
};

use crate::card_sheet::{self, CardSource, Spec};
use crate::cards::color;
use crate::cards::draw::{Card, Format, Item};
use crate::cards::fit::Measure;
use crate::cards::motion::{Frame, Scene};
use crate::cards::paint;
use crate::cards::story::{Kind, Stage, Story, scene};
use crate::cards::year::{self, Look, Year};
use crate::i18n::t;
use crate::{Animations, AppState, AppWindow, CanvasItem, Page, Phone, StoryState};

/// Slaytın ekranda kaldığı süre (ms); izin çizimi daha uzun sürer.
const STAY: f32 = 7000.0;
const STAY_TRACE: f32 = 9000.0;
/// Sade harekette tek geçiş: kısa solma.
const FADE: f32 = 160.0;
/// Bir adımda en çok bu kadar ilerlenir (uyuyan pencere slayt atlatmasın).
const MAX_STEP: f32 = 120.0;

type Pixels = SharedPixelBuffer<Rgba8Pixel>;

/// Çizilmeye hazır slayt. Görüntüler ekrandaki tam boyundadır; aynı kapak bir kez tutulur.
struct Ready {
    scene: Scene,
    pixels: Vec<Pixels>,
    /// Öğe başına `pixels` sırası.
    uses: Vec<Option<usize>>,
}

fn prepare(scene: Scene, scale: f32) -> Ready {
    let mut pixels = Vec::new();
    let mut known: HashMap<(usize, [u32; 4]), usize> = HashMap::new();
    let uses = scene
        .card
        .items
        .iter()
        .map(|item| {
            let Item::Image {
                w, h, cover, focus, ..
            } = item
            else {
                return None;
            };
            // Üst üste kapaklar aynı boydadır: yuvarlama farkı bir pikseli geçmez.
            let size = [w * scale, h * scale, focus.0, focus.1].map(f32::to_bits);
            let key = (Arc::as_ptr(cover) as usize, size);
            if let Some(i) = known.get(&key) {
                return Some(*i);
            }
            let img = paint::picture(item, scale)?;
            pixels.push(Pixels::clone_from_slice(
                img.as_raw(),
                img.width(),
                img.height(),
            ));
            known.insert(key, pixels.len() - 1);
            Some(pixels.len() - 1)
        })
        .collect();
    Ready {
        scene,
        pixels,
        uses,
    }
}

/// Ekrandaki slayt.
struct Shown {
    ready: Arc<Ready>,
    images: Vec<Image>,
    model: std::rc::Rc<VecModel<CanvasItem>>,
}

impl Shown {
    fn item(&self, i: usize, t: f32) -> CanvasItem {
        let image = self.ready.uses[i].map(|u| self.images[u].clone());
        match self.ready.scene.frame(i, t) {
            Some(f) => canvas(&f, image),
            None => CanvasItem::default(),
        }
    }
}

/// Öğenin o anki hâli. Yazı ve çizgide saydamlık renktedir, yalnız görüntüde katmandır.
fn canvas(f: &Frame, image: Option<Image>) -> CanvasItem {
    let mut out = paint::canvas_item(&f.item, image);
    if f.alpha < 1.0 {
        if matches!(f.item, Item::Image { .. }) {
            out.hidden = 1.0 - f.alpha;
        } else {
            let alpha = f32::from(out.tint.alpha()) / 255.0 * f.alpha;
            out.tint = out.tint.with_alpha(alpha);
        }
    }
    out.cut = f.cut;
    out
}

/// Slaytın sırası ve saati.
#[derive(Default)]
struct Player {
    index: usize,
    /// Slaytın saati (hareket hızı ayarıyla ölçeklenir) ve ekranda kaldığı gerçek süre.
    clock: f32,
    stayed: f32,
    held: bool,
    paused: bool,
}

struct Open {
    data: Arc<Story>,
    kinds: Vec<Kind>,
    stage: Option<(Stage, f32)>,
    ready: Vec<Option<Arc<Ready>>>,
    shown: Option<Shown>,
    player: Player,
    /// Boyut ya da veri değişince eski hazırlıklar atılır.
    ticket: u64,
    last_tick: Option<Instant>,
}

thread_local! {
    static OPEN: RefCell<Option<Open>> = const { RefCell::new(None) };
    static TICKET: RefCell<u64> = const { RefCell::new(0) };
}

fn next_ticket() -> u64 {
    TICKET.with_borrow_mut(|t| {
        *t += 1;
        *t
    })
}

/// Hikâyenin hareket düzeyi: 0 kapalı, 1 sade, 2 ve üstü tam. Telefonda "hafif mod" bir ayar değil, çizim yolunun kendisidir:
/// yalnız orada düzeyi "Sade"ye indirmez. Kullanıcının hareket ayarı, sistemin animasyon ayarı,
/// Pil dostu ve oyun modu her yerde geçerlidir.
fn level(ui: &AppWindow) -> i32 {
    let a = Animations::get(ui);
    if !ui.global::<Phone>().get_enabled() {
        return a.get_level();
    }
    if !a.get_enabled() || a.get_style() == 2 || crate::game::ui_quiet() {
        return 0;
    }
    let s = ui.global::<crate::SettingsState>();
    let stored = s.get_motion_level().clamp(0, 3) as u8;
    let system = crate::motion::system_animations();
    let level = crate::motion::effective_level(stored, s.get_motion_system(), system, false);
    let level = i32::from(level);
    if a.get_style() == 1 {
        level.min(1)
    } else {
        level
    }
}

/// Hareketin hızı: 1 olağan, 2 iki kat hızlı.
fn speed(ui: &AppWindow) -> f32 {
    Animations::get(ui).get_speed().clamp(75, 150) as f32 / 100.0
}

pub fn is_open() -> bool {
    OPEN.with_borrow(Option::is_some)
}

/// Hikâyeyi açar. İlk slayt, alan ölçüsü bilinip hazırlanınca görünür.
pub fn open(ui: &AppWindow, data: Arc<Story>) {
    let kinds = data.slides();
    let s = ui.global::<StoryState>();
    s.set_items(ModelRc::default());
    s.set_count(kinds.len() as i32);
    s.set_ground(rgb(year::palette(&data.year, Look::Night).ground));
    OPEN.set(Some(Open {
        ready: vec![None; kinds.len()],
        data,
        kinds,
        stage: None,
        shown: None,
        player: Player::default(),
        ticket: next_ticket(),
        last_tick: None,
    }));
    s.set_slide(-1);
    s.set_slide(0);
}

pub fn close(ui: &AppWindow) {
    if OPEN.take().is_none() {
        return;
    }
    let s = ui.global::<StoryState>();
    s.set_slide(-1);
    s.set_ticking(false);
    // Kapaklar bellekte durmasın.
    s.set_items(ModelRc::default());
    // Yılın şarkısının dalgası artık beklenmiyor: çalan şarkınınki ona takılı kalmasın. Kapanış
    // sayfa durumu ödünçteyken de gelebilir, bu yüzden sıraya konur.
    crate::pages::controller::post_pages(|p| p.card_wave_done());
    ui.global::<AppState>().invoke_restore_focus();
}

fn rgb([r, g, b]: color::Rgb) -> Color {
    Color::from_rgb_u8(r, g, b)
}

/// `key` şarkısının dalgası sonradan geldi: henüz gösterilmeyen slaytlar onunla hazırlanır.
pub fn on_peaks(ui: &AppWindow, peaks: &[u8]) {
    let changed = OPEN.with_borrow_mut(|o| {
        let Some(o) = o else { return false };
        let mut data = (*o.data).clone();
        let Some(song) = &mut data.year.song else {
            return false;
        };
        song.peaks = peaks.to_vec();
        o.data = Arc::new(data);
        let now = o.player.index;
        for (i, kind) in o.kinds.iter().enumerate() {
            // Ekrandaki slayt izlenirken değişmez.
            if *kind == Kind::Song && i != now {
                o.ready[i] = None;
            }
        }
        o.ticket = next_ticket();
        true
    });
    if changed {
        build(ui);
    }
}

fn resized(ui: &AppWindow, w: f32, h: f32, above: f32, below: f32) {
    if w < 40.0 || h < 40.0 {
        return;
    }
    let changed = OPEN.with_borrow_mut(|o| {
        let Some(o) = o else { return false };
        let stage = Stage::new(w, h, above, below);
        if o.stage == Some(stage) {
            return false;
        }
        o.stage = Some(stage);
        o.ready.iter_mut().for_each(|r| *r = None);
        o.ticket = next_ticket();
        true
    });
    if changed {
        build(ui);
    }
}

/// Eksik slaytları kart iş parçacığında hazırlatır; önce ekrandaki, sonra ardındakiler.
fn build(ui: &AppWindow) {
    let sf = ui.window().scale_factor();
    let jobs = OPEN.with_borrow(|o| {
        let o = o.as_ref()?;
        let (stage, k) = o.stage?;
        let n = o.kinds.len();
        let order: Vec<(usize, Kind)> = (0..n)
            .map(|i| (o.player.index + i) % n)
            .filter(|i| o.ready[*i].is_none())
            .map(|i| (i, o.kinds[i]))
            .collect();
        Some((order, o.data.clone(), stage, k, o.ticket))
    });
    let Some((order, data, stage, k, ticket)) = jobs else {
        return;
    };
    for (i, kind) in order {
        let (data, weak) = (data.clone(), ui.as_weak());
        paint::submit(move |painter| {
            let Some(p) = painter else {
                let _ = weak.upgrade_in_event_loop(|ui| {
                    if is_open() {
                        close(&ui);
                        let text = t("Kart hazırlanamadı. Yeniden dene.").to_string();
                        crate::bridge::post(move |sh| sh.show_toast(&text));
                    }
                });
                return;
            };
            let ready = Arc::new(prepare(scene(&data, kind, stage, p), k * sf));
            let _ = weak.upgrade_in_event_loop(move |ui| {
                let show = OPEN.with_borrow_mut(|o| {
                    let Some(o) = o.as_mut().filter(|o| o.ticket == ticket) else {
                        return false;
                    };
                    o.ready[i] = Some(ready);
                    o.player.index == i
                });
                if show {
                    show_slide(&ui);
                }
            });
        });
    }
}

/// Sıradaki slaytı ekrana koyar (hazırsa). Saat, boyut değişiminde kaldığı yerden sürer.
fn show_slide(ui: &AppWindow) {
    let level = level(ui);
    let s = ui.global::<StoryState>();
    OPEN.with_borrow_mut(|o| {
        let Some(o) = o else { return };
        let i = o.player.index;
        let (Some(ready), Some((stage, k))) = (o.ready[i].clone(), o.stage) else {
            return;
        };
        let images = ready
            .pixels
            .iter()
            .map(|p| Image::from_rgba8(p.clone()))
            .collect();
        let shown = Shown {
            model: std::rc::Rc::new(VecModel::default()),
            images,
            ready,
        };
        let t = if level >= 2 { o.player.clock } else { f32::MAX };
        let card = &shown.ready.scene.card;
        shown.model.set_vec(
            (0..card.items.len())
                .map(|n| shown.item(n, t))
                .collect::<Vec<_>>(),
        );
        s.set_k(k);
        s.set_wide(stage.wide);
        s.set_card_w(stage.w);
        s.set_card_h(stage.h);
        s.set_margin(stage.margin());
        s.set_top(stage.top);
        s.set_foot(stage.foot());
        s.set_ground(rgb(card.ground));
        s.set_ink(rgb(ink(card.ground)));
        s.set_last(o.kinds[i] == Kind::End);
        s.set_short(o.kinds[i] == Kind::Short);
        s.set_spoken(spoken(card).into());
        s.set_items(ModelRc::from(shown.model.clone()));
        s.set_slide(i as i32);
        s.set_veil(if level == 1 && o.player.clock < FADE {
            1.0 - o.player.clock / FADE
        } else {
            0.0
        });
        o.shown = Some(shown);
        o.last_tick = None;
    });
    sync(ui, level);
}

/// Düğmelerin rengi: zemin açıksa koyu, koyuysa beyaz.
fn ink(ground: color::Rgb) -> color::Rgb {
    let (dark, light) = ([0x1a, 0x16, 0x10], [0xff, 0xff, 0xff]);
    if color::contrast(dark, ground) > color::contrast(light, ground) {
        dark
    } else {
        light
    }
}

fn spoken(card: &Card) -> String {
    let texts: Vec<&str> = card
        .items
        .iter()
        .filter_map(|i| match i {
            Item::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    texts.join(" ")
}

fn stay(kind: Kind) -> f32 {
    if kind == Kind::Trace {
        STAY_TRACE
    } else {
        STAY
    }
}

/// Zamanlayıcının gerekip gerekmediğini ve ilerleme parçasını yazar.
fn sync(ui: &AppWindow, level: i32) {
    let s = ui.global::<StoryState>();
    OPEN.with_borrow(|o| {
        let Some(o) = o else { return };
        let p = &o.player;
        let kind = o.kinds[p.index];
        let auto = level >= 2 && !matches!(kind, Kind::End | Kind::Short);
        let length = match (&o.shown, level) {
            (Some(s), 2..) => s.ready.scene.length,
            (Some(_), 1) => FADE,
            _ => 0.0,
        };
        let drawing = p.clock < length;
        let stopped = p.held || p.paused;
        s.set_auto_play(auto);
        s.set_paused(p.paused);
        s.set_drawing(drawing);
        s.set_ticking(o.shown.is_some() && !stopped && (drawing || auto));
        s.set_progress(if auto {
            (p.stayed / stay(kind)).min(1.0)
        } else {
            1.0
        });
    });
}

fn tick(ui: &AppWindow) {
    let dt = OPEN.with_borrow_mut(|o| {
        let o = o.as_mut()?;
        let now = Instant::now();
        let before = o.last_tick.replace(now)?;
        Some(now.duration_since(before).as_secs_f32() * 1000.0)
    });
    if let Some(dt) = dt {
        advance(ui, dt);
    }
}

/// Saati `dt` ms ilerletir; süresi dolan slayttan sıradakine geçer.
#[doc(hidden)]
pub fn advance(ui: &AppWindow, dt: f32) {
    let level = level(ui);
    let speed = speed(ui);
    let mut turn = false;
    let mut veil = 0.0;
    OPEN.with_borrow_mut(|o| {
        let Some(o) = o else { return };
        let p = &mut o.player;
        let Some(shown) = o.shown.as_ref().filter(|_| !p.held && !p.paused) else {
            return;
        };
        let dt = dt.clamp(0.0, MAX_STEP);
        let from = p.clock;
        p.clock += dt * speed;
        p.stayed += dt;
        if level >= 2 {
            for i in 0..shown.ready.scene.card.items.len() {
                if shown.ready.scene.moves(i, from) {
                    shown.model.set_row_data(i, shown.item(i, p.clock));
                }
            }
            let kind = o.kinds[p.index];
            turn = p.stayed >= stay(kind) && p.index + 1 < o.kinds.len();
        } else if level == 1 {
            veil = (1.0 - p.clock / FADE).max(0.0);
        }
    });
    if turn {
        go(ui, 1);
    } else {
        ui.global::<StoryState>().set_veil(veil);
        sync(ui, level);
    }
}

/// Bir slayt ileri ya da geri.
fn go(ui: &AppWindow, by: isize) {
    let moved = OPEN.with_borrow_mut(|o| {
        let Some(o) = o else { return false };
        let to = o.player.index as isize + by;
        let Some(to) = usize::try_from(to).ok().filter(|t| *t < o.kinds.len()) else {
            return false;
        };
        o.player = Player {
            index: to,
            ..Player::default()
        };
        true
    });
    if moved {
        show_slide(ui);
    }
}

fn restart(ui: &AppWindow) {
    OPEN.with_borrow_mut(|o| {
        if let Some(o) = o {
            o.player = Player::default();
        }
    });
    show_slide(ui);
}

fn change(ui: &AppWindow, f: impl FnOnce(&mut Player)) {
    OPEN.with_borrow_mut(|o| {
        if let Some(o) = o {
            f(&mut o.player);
            o.last_tick = None;
        }
    });
    sync(ui, level(ui));
}

/// Yıl kartının çizimi.
struct YearSource(Year);

impl CardSource for YearSource {
    fn card(&self, look: i32, format: Format, measure: &dyn Measure) -> Card {
        year::card(&self.0, Look::from_index(look), format, measure)
    }
}

/// Yıl kartını paylaşım sayfasında açar.
pub fn share(ui: &AppWindow, d: &Year) {
    let seed = d.song.as_ref().and_then(|s| s.picture.seed);
    let phone = ui.global::<Phone>().get_enabled();
    card_sheet::open(
        ui,
        Spec {
            kind: "year",
            title: t("Yıl kartı").to_string(),
            looks: Look::ALL
                .map(|l| {
                    let name = match l {
                        Look::Night => t("Gece"),
                        Look::Color => t("Renk"),
                        Look::Paper => t("Kâğıt"),
                    };
                    (l.index(), name.to_string())
                })
                .to_vec(),
            // Telefonda ilk açılış hikâye biçimindedir; sonra son seçim hatırlanır.
            format: if phone { Format::Story } else { Format::Post },
            accent: color::on_surface(seed.as_ref(), card_sheet::SURFACE),
            text: Some(card_sheet::TextAction::text(year::share_text(d))),
            file: card_sheet::file_stem("Flowy", &d.days.year.to_string()),
            source: Arc::new(YearSource(d.clone())),
        },
    );
}

pub fn install(ui: &AppWindow) {
    let s = ui.global::<StoryState>();
    let with = |f: fn(&AppWindow)| {
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                f(&ui);
            }
        }
    };
    s.on_tick(with(tick));
    s.on_next(with(|ui| go(ui, 1)));
    s.on_prev(with(|ui| go(ui, -1)));
    s.on_restart(with(restart));
    s.on_close(with(close));
    s.on_toggle_pause(with(|ui| change(ui, |p| p.paused = !p.paused)));
    s.on_share(with(|ui| {
        let year = OPEN.with_borrow(|o| Some(o.as_ref()?.data.year.clone()));
        if let Some(year) = year {
            share(ui, &year);
        }
    }));
    s.on_leave(with(|ui| {
        close(ui);
        ui.global::<AppState>()
            .invoke_navigate(Page::Home, "".into());
    }));
    let weak = ui.as_weak();
    s.on_hold(move |on| {
        if let Some(ui) = weak.upgrade() {
            change(&ui, |p| p.held = on);
        }
    });
    let weak = ui.as_weak();
    s.on_resized(move |w, h, above, below| {
        if let Some(ui) = weak.upgrade() {
            resized(&ui, w, h, above, below);
        }
    });
}
