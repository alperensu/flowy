//! Masaüstü mini oynatıcı: pencere yaşam döngüsü, çalma durumunun yansıtılması ve geçişler.
//!
//! Pencere ilk açılışta kurulur, sonra gizlenip yeniden gösterilir. Hiçbir zaman odağı almaz
//! (oyun, düzenleyici ya da tarayıcı klavyeyi kaybetmez); yalnız Flowy'den klavyeyle açılınca
//! klavye odağı ona geçer. Konum ve boy kaydedilir; kayıtlı ekran yoksa ana ekranın sağ alt
//! köşesinde açılır.
//!
//! Veri çekirdek olaylarından gelir ([`core_event`]), `AppState` yansımasından değil: oyun
//! modunda ana pencerenin konumu ve kapağı bilerek güncellenmez, mini oynatıcı ise tam da o
//! sırada kullanılır. Durgunken hiçbir şey çizilmez: dalgada yalnız çubuk, yuvada yalnız saniye
//! değişince arayüze yazılır. Gizliyken zamanlayıcı da hesap da yoktur.

use crossbeam_channel::Sender;
use slint::{
    Color, ComponentHandle, Image, PhysicalPosition, Rgba8Pixel, SharedPixelBuffer, Timer,
    TimerMode,
};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use crate::bridge::with_shell;
use crate::cards::color::{self, Mode, Palette, Rgb, Seed};
use crate::cards::wave::{self, Bars};
use crate::pages::controller::with_pages;
use crate::{
    Animations, AppState, AppWindow, MiniColors, MiniPlayer, Pages, Settings, StoreJob, warn,
};
use flowy_core::{AppCommand, CoreEvent, track_key};
use flowy_store::Store;
use geom::{Area, Rect, Size};
use view::{Feed, Icon};

pub mod geom;
#[cfg(windows)]
mod native;
pub mod view;

const POSITION_KEY: &str = "ui.mini_position";
/// `i32` 0..=2: şerit, normal, büyük.
const SIZE_KEY: &str = "ui.mini_size";
/// `bool`, varsayılan açık: söz satırı görünsün.
const LYRIC_KEY: &str = "ui.mini_lyric";

/// Tema, yazı boyu, hareket ve ses gibi ana pencereden okunan ayarların yoklanma aralığı.
const SETTINGS_EVERY: Duration = Duration::from_millis(500);
/// Yeni şarkının kapağı bu süre içinde gelmezse kapaksız görünüme geçilir.
const COVER_WAIT: Duration = Duration::from_millis(700);

/// Kapak görüntüsü ve ait olduğu şarkı.
struct Cover {
    key: String,
    /// `None`: görüntü alınamadı.
    pixels: Option<SharedPixelBuffer<Rgba8Pixel>>,
}

/// Pencereden bağımsız durum: olaylar her zaman buraya yazılır.
#[derive(Default)]
struct Data {
    feed: Feed,
    cover: Option<Cover>,
    peaks: Option<(String, Arc<Vec<u8>>)>,
    lyric_index: i32,
}

/// Dalga yollarının girdisi. Slint yolu çizim sırasında ister; pencere durumuna dokunmasın diye
/// ayrı tutulur.
#[derive(Default)]
struct Wave {
    peaks: Option<Arc<Vec<u8>>>,
    bars: Option<Bars>,
    scale: f32,
    /// Çubukların tabanı (mantıksal).
    base: f32,
    hanging: bool,
}

struct Mini {
    ui: MiniPlayer,
    main: slint::Weak<AppWindow>,
    tx: Sender<StoreJob>,
    opened: bool,
    size: Size,
    show_lyric: bool,
    stored: Option<(i32, i32)>,
    settings_timer: Timer,
    step_timer: Timer,
    size_timer: Timer,
    /// Şarkı geçişinin hangi basamağında (0: durgun).
    step: u8,
    /// Ekranda görünen şarkı; `None` ise hiç yazılmadı.
    shown: Option<String>,
    /// Renk tohumu (şarkı anahtarıyla; kapaksızsa `None`).
    seed: Option<(String, Option<Seed>)>,
    /// Çizilmiş kapağın kimliği: şarkı, kaynak genişliği, hedef boy.
    drawn_cover: Option<(String, u32, i32, i32)>,
    wave_id: Option<(usize, Size, u32, bool)>,
    /// Sisteme en son verilen kenar rengi.
    border: Option<Rgb>,
    drag: Option<(f32, f32)>,
}

thread_local! {
    static MINI: RefCell<Option<Mini>> = const { RefCell::new(None) };
    static DATA: RefCell<Data> = RefCell::new(Data::default());
    static WAVE: RefCell<Wave> = RefCell::new(Wave::default());
    static OPEN: Cell<bool> = const { Cell::new(false) };
    static SYNC_QUEUED: Cell<bool> = const { Cell::new(false) };
}

/// Kayıtlı sol-üst köşe, bir monitörün içinde ve tutulabilir bir parça görünür mü.
pub(crate) fn visible_on(monitors: &[(i32, i32, u32, u32)], x: i32, y: i32) -> bool {
    monitors.iter().any(|&(mx, my, w, h)| {
        x >= mx
            && y >= my
            && i64::from(x) + 80 < i64::from(mx) + i64::from(w)
            && i64::from(y) + 24 < i64::from(my) + i64::from(h)
    })
}

// --- Dışarıdan gelen veri -------------------------------------------------------------------

/// Mini oynatıcı ekranda mı.
pub fn is_open() -> bool {
    OPEN.with(Cell::get)
}

/// Kapağın istenen en kısa kenarı (fiziksel piksel); pencere kapalıysa `None`.
pub fn cover_px() -> Option<u32> {
    if !is_open() {
        return None;
    }
    MINI.with(|m| {
        let m = m.try_borrow().ok()?;
        let m = m.as_ref()?;
        let (w, h) = m.size.cover();
        Some((w.max(h) * m.ui.window().scale_factor()).ceil() as u32)
    })
}

/// Çekirdek olayı (arayüz iş parçacığı). Oyun modundan etkilenmez.
pub fn core_event(ev: &CoreEvent) {
    match ev {
        CoreEvent::Position { ms, duration_ms } => {
            let was_loading = DATA.with_borrow_mut(|d| {
                let was = d.feed.loading;
                d.feed.position(*ms, *duration_ms);
                was
            });
            if was_loading {
                queue_sync();
            } else if is_open() {
                with_mini(Mini::push_position);
            }
        }
        CoreEvent::NowPlaying(np) => {
            DATA.with_borrow_mut(|d| {
                let key = np.track.as_ref().map(track_key).unwrap_or_default();
                if d.feed.now_playing(&key, np.state) {
                    d.lyric_index = -1;
                }
                if let Some(t) = &np.track {
                    d.feed.has_art = !t.thumbnails.is_empty();
                    d.feed.remote = !flowy_core::is_local(t);
                    if d.feed.duration_ms == 0 {
                        d.feed.duration_ms = t.duration_ms.unwrap_or(0);
                    }
                }
            });
            queue_sync();
        }
        // Söz kartı başka bir şarkının dalgasını istemiş olabilir.
        CoreEvent::Peaks { key, peaks } if DATA.with_borrow(|d| d.feed.key == *key) => {
            on_peaks(key.clone(), peaks.clone())
        }
        CoreEvent::LikedChanged { .. } | CoreEvent::OfflineChanged(_) => queue_sync(),
        _ => {}
    }
}

/// Şarkının dalgası hazır.
pub fn on_peaks(key: String, peaks: Arc<Vec<u8>>) {
    DATA.with_borrow_mut(|d| d.peaks = Some((key, peaks)));
    queue_sync();
}

/// Çalan şarkının kapağı geldi (`None`: alınamadı).
pub fn on_cover(key: &str, pixels: Option<&SharedPixelBuffer<Rgba8Pixel>>) {
    DATA.with_borrow_mut(|d| {
        let width = |c: &Cover| c.pixels.as_ref().map_or(0, |p| p.width());
        // Aynı şarkının büyük kapağı varken küçüğü (ya da hata) onun yerine geçmez.
        if d.cover
            .as_ref()
            .is_some_and(|c| c.key == key && width(c) >= pixels.map_or(0, |p| p.width()).max(1))
        {
            return;
        }
        d.cover = Some(Cover {
            key: key.to_string(),
            pixels: pixels.cloned(),
        });
    });
    queue_sync();
}

/// Zaman eşli sözün çalan satırı değişti; `index` -1 ise söz yok ya da daha başlamadı.
pub fn on_lyric(index: i32, line: impl FnOnce() -> Option<String>) {
    let changed = DATA.with_borrow_mut(|d| {
        if d.lyric_index == index {
            return false;
        }
        d.lyric_index = index;
        let line = if index >= 0 { line() } else { None };
        // Sözsüz bölüm ("…" ya da nota) satır sayılmaz: yuvada zaman görünür.
        let line = line.filter(|l| l.chars().any(char::is_alphanumeric));
        let changed = d.feed.lyric != line;
        d.feed.lyric = line;
        changed
    });
    if changed && is_open() {
        with_mini(Mini::push_position);
    }
}

/// Sözler yeniden yüklendi: satır sırası aynı kalsa da metin değişmiş olabilir.
pub fn reset_lyric() {
    on_lyric(-1, || None);
}

/// Ana pencerede bir şey değişti (ses, beğeni, tema): bir sonraki turda eşitlenir.
pub fn queue_sync() {
    if !is_open() || SYNC_QUEUED.with(|q| q.replace(true)) {
        return;
    }
    Timer::single_shot(Duration::ZERO, || {
        SYNC_QUEUED.with(|q| q.set(false));
        sync();
    });
}

fn with_mini(f: impl FnOnce(&mut Mini)) {
    MINI.with(|m| {
        if let Ok(mut m) = m.try_borrow_mut()
            && let Some(m) = m.as_mut()
            && m.opened
        {
            f(m);
        }
    });
}

fn sync() {
    let offline = open_parts()
        .and_then(|(_, _, main)| main)
        .is_some_and(|main| main.global::<Pages>().get_offline());
    // Diskte olup olmadığı yalnız çevrimdışıyken sorulur.
    let mut on_disk = false;
    if offline {
        with_pages(|p| on_disk = p.now_on_disk());
    }
    DATA.with_borrow_mut(|d| {
        d.feed.offline = offline;
        d.feed.on_disk = on_disk;
    });
    with_mini(Mini::sync);
}

// --- Pencere --------------------------------------------------------------------------------

#[cfg(windows)]
fn hwnd(ui: &MiniPlayer) -> Option<windows_sys::Win32::Foundation::HWND> {
    crate::window::win32_hwnd(ui.window()).map(|h| h.0)
}

#[cfg(windows)]
fn areas(_main: Option<&AppWindow>) -> Vec<Area> {
    native::areas()
}

#[cfg(not(windows))]
fn areas(main: Option<&AppWindow>) -> Vec<Area> {
    use slint::winit_030::WinitWindowAccessor;
    main.and_then(|m| {
        m.window().with_winit_window(|w| {
            w.available_monitors()
                .map(|m| Area {
                    work: Rect::new(
                        m.position().x,
                        m.position().y,
                        m.size().width as i32,
                        m.size().height as i32,
                    ),
                    scale: m.scale_factor() as f32,
                })
                .collect()
        })
    })
    .unwrap_or_default()
}

#[cfg(target_os = "linux")]
fn x11(window: &slint::Window) -> bool {
    use slint::winit_030::{
        WinitWindowAccessor,
        winit::raw_window_handle::{HasWindowHandle, RawWindowHandle},
    };
    window
        .with_winit_window(|w| {
            w.window_handle().is_ok_and(|handle| {
                matches!(
                    handle.as_raw(),
                    RawWindowHandle::Xlib(_) | RawWindowHandle::Xcb(_)
                )
            })
        })
        .unwrap_or(false)
}

fn window_rect(ui: &MiniPlayer) -> Rect {
    #[cfg(windows)]
    if let Some(r) = hwnd(ui).and_then(native::rect) {
        return r;
    }
    let (p, s) = (ui.window().position(), ui.window().size());
    Rect::new(p.x, p.y, s.width as i32, s.height as i32)
}

/// Konum ve boyu uygular. `MINI` ödünç alınmışken çağrılmaz: yer değişimi yeni ölçek ve boyut
/// olaylarını hemen üretebilir.
fn apply_rect(ui: &MiniPlayer, r: Rect) {
    #[cfg(windows)]
    if let Some(h) = hwnd(ui) {
        native::set_rect(h, r);
        return;
    }
    #[cfg(target_os = "linux")]
    if !x11(ui.window()) {
        ui.window()
            .set_size(slint::PhysicalSize::new(r.w as u32, r.h as u32));
        return;
    }
    ui.window().set_position(PhysicalPosition::new(r.x, r.y));
    ui.window()
        .set_size(slint::PhysicalSize::new(r.w as u32, r.h as u32));
}

/// winit penceresi oluştu: araç penceresi stili, sistem köşesi, kesin yer.
fn window_ready(focus: bool) {
    let Some((ui, size, main)) = open_parts() else {
        return;
    };
    #[cfg(windows)]
    if let Some(h) = hwnd(&ui) {
        native::attach(h, || {
            Timer::single_shot(Duration::from_millis(250), recover);
        });
        ui.set_square(!native::round_corners(h));
        if focus {
            native::focus(h);
        }
    }
    #[cfg(not(windows))]
    {
        let _ = focus;
        ui.set_square(true);
    }
    let stored = MINI.with_borrow(|m| m.as_ref().and_then(|m| m.stored));
    if let Some((r, _)) = geom::place(stored, size, &areas(main.as_ref())) {
        apply_rect(&ui, r);
    }
    with_mini(|m| m.push_colors());
    queue_sync();
}

/// Ekran çıkarıldı, çözünürlük ya da görev çubuğu değişti: pencere görünür alana döner. Kayıtlı
/// konum değişmez; ekran geri takılınca bir sonraki açılış eski yerindedir.
fn recover() {
    let Some((ui, size, main)) = open_parts() else {
        return;
    };
    let r = window_rect(&ui);
    if let Some((next, _)) = geom::place(Some((r.x, r.y)), size, &areas(main.as_ref()))
        && next != r
    {
        apply_rect(&ui, next);
    }
    queue_sync();
}

fn open_parts() -> Option<(MiniPlayer, Size, Option<AppWindow>)> {
    MINI.with(|m| {
        let m = m.try_borrow().ok()?;
        let m = m.as_ref().filter(|m| m.opened)?;
        Some((m.ui.clone_strong(), m.size, m.main.upgrade()))
    })
}

/// Yalnız testler: açık pencerenin bileşeni.
#[doc(hidden)]
pub fn ui_for_test() -> Option<MiniPlayer> {
    open_parts().map(|(ui, _, _)| ui)
}

/// Pencerenin üstünde durduğu ekran.
fn current_area(main: Option<&AppWindow>, r: &Rect) -> Option<Area> {
    let all = areas(main);
    geom::area_of(&all, r).or_else(|| all.first().copied())
}

#[cfg(windows)]
fn drag_move() {
    let Some((ui, size, _)) = open_parts() else {
        return;
    };
    let grip = MINI.with_borrow(|m| m.as_ref().and_then(|m| m.drag));
    let (Some((x, y)), Some((cx, cy))) = (grip, native::cursor()) else {
        return;
    };
    // Tutulan nokta mantıksal pikseldir: farklı ölçekli ekrana geçince de imlecin altında kalır.
    let scale = ui.window().scale_factor();
    let (w, h) = size.physical(scale);
    let px = |v: f32| (v * scale).round() as i32;
    apply_rect(&ui, Rect::new(cx - px(x), cy - px(y), w, h));
}

#[cfg(not(windows))]
fn drag_move() {
    use slint::winit_030::WinitWindowAccessor;
    if let Some((ui, _, _)) = open_parts() {
        ui.window().with_winit_window(|w| w.drag_window().ok());
    }
}

fn drag_end() {
    with_mini(|m| m.drag = None);
    let Some((ui, _, main)) = open_parts() else {
        return;
    };
    let r = window_rect(&ui);
    let Some(area) = current_area(main.as_ref(), &r) else {
        return;
    };
    #[cfg(windows)]
    let free = native::shift_down();
    #[cfg(not(windows))]
    let free = false;
    let next = geom::settle(r, &area, free);
    if next != r {
        apply_rect(&ui, next);
    }
    with_mini(|m| m.save_position((next.x, next.y)));
    queue_sync();
}

/// Boyu değiştirir: içerik zemine solar, pencere tek adımda büyür, içerik belirir.
fn set_size(size: Size) {
    let Some((ui, now, _)) = open_parts() else {
        return;
    };
    if now == size {
        return;
    }
    if ui.get_lively() {
        ui.set_covered(true);
        with_mini(|m| {
            m.size_timer.start(
                TimerMode::SingleShot,
                Duration::from_millis(80),
                move || apply_size(size),
            )
        });
    } else {
        apply_size(size);
    }
}

fn apply_size(size: Size) {
    let Some((ui, _, main)) = open_parts() else {
        return;
    };
    let r = window_rect(&ui);
    with_mini(|m| {
        m.size = size;
        m.persist(SIZE_KEY, size.index());
        m.ui.set_size(size.index());
        m.sync();
    });
    if let Some(area) = current_area(main.as_ref(), &r) {
        let next = geom::resize(r, size.physical(ui.window().scale_factor()), &area.work);
        apply_rect(&ui, next);
        with_mini(|m| m.save_position((next.x, next.y)));
    }
    ui.set_covered(false);
    with_shell(|s| s.request_mini_cover());
}

fn open_main() {
    if let Some((_, _, Some(main))) = open_parts() {
        crate::window::show_main(main.window());
    }
}

/// Sağ tık menüsü.
#[cfg(windows)]
fn show_menu() {
    use crate::i18n::t;
    let Some((ui, size, _)) = open_parts() else {
        return;
    };
    let Some(h) = hwnd(&ui) else { return };
    let lyric = MINI.with_borrow(|m| m.as_ref().is_some_and(|m| m.show_lyric));
    let item = |label, checked| Some(native::Item { label, checked });
    let items = [
        item(t("Şerit"), size == Size::Strip),
        item(t("Normal"), size == Size::Normal),
        item(t("Büyük"), size == Size::Large),
        None,
        item(t("Sözü göster"), lyric),
        None,
        item(t("Flowy'yi aç"), false),
        item(t("Kapat"), false),
    ];
    match native::menu(h, &items) {
        Some(i @ 0..=2) => set_size(Size::from_index(i as i32)),
        Some(4) => with_mini(|m| {
            m.show_lyric = !lyric;
            m.persist(LYRIC_KEY, !lyric);
            m.push_position();
        }),
        Some(6) => open_main(),
        Some(7) => close(),
        _ => {}
    }
}

#[cfg(target_os = "linux")]
fn show_menu() {
    if let Some((_, size, _)) = open_parts() {
        set_size(size.next());
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
fn show_menu() {}

// --- Arayüze yazma --------------------------------------------------------------------------

fn rgb([r, g, b]: Rgb) -> Color {
    Color::from_rgb_u8(r, g, b)
}

/// Kapağı `w`×`h` alana kırparak sığdırır (yatayda ortadan, dikeyde %45'ten).
fn crop_cover(px: &SharedPixelBuffer<Rgba8Pixel>, w: u32, h: u32) -> Option<Image> {
    let (sw, sh) = (px.width(), px.height());
    if w == 0 || h == 0 || sw == 0 || sh == 0 {
        return None;
    }
    let source = image::RgbaImage::from_raw(sw, sh, px.as_bytes().to_vec())?;
    let zoom = (w as f32 / sw as f32).max(h as f32 / sh as f32);
    let cw = ((w as f32 / zoom).round() as u32).clamp(1, sw);
    let ch = ((h as f32 / zoom).round() as u32).clamp(1, sh);
    let x = (sw - cw) / 2;
    let y = ((sh - ch) as f32 * 0.45).round() as u32;
    let part = image::imageops::crop_imm(&source, x, y, cw, ch).to_image();
    let out = if (cw, ch) == (w, h) {
        part
    } else {
        image::imageops::resize(&part, w, h, image::imageops::FilterType::CatmullRom)
    };
    Some(Image::from_rgba8(SharedPixelBuffer::clone_from_slice(
        out.as_raw(),
        w,
        h,
    )))
}

/// Boyun dalga düzeni: çubuklar ve tabanları. `hanging`: çubuklar kapağın altından sarkar.
fn wave_layout(size: Size, hanging: bool, scale: f32) -> (Bars, f32) {
    match size {
        Size::Strip => (Bars::new(66.0, 246.0, 2.0, 1.0, scale), 50.0),
        Size::Normal => (Bars::new(116.0, 216.0, 2.0, 1.0, scale), 96.0),
        Size::Large if hanging => (Bars::new(0.0, 280.0, 3.0, 1.0, scale), 204.0),
        Size::Large => (Bars::new(16.0, 248.0, 2.0, 1.0, scale), 228.0),
    }
}

impl Mini {
    fn persist<T: serde::Serialize + Send + 'static>(&self, key: &'static str, value: T) {
        let _ = self.tx.send(Box::new(move |s| {
            if let Err(e) = s.set(key, &value) {
                warn(format!("mini oynatıcı ayarı kaydedilemedi ({key}): {e:#}"));
            }
        }));
    }

    fn save_position(&mut self, position: (i32, i32)) {
        #[cfg(target_os = "linux")]
        if !x11(self.ui.window()) {
            return;
        }
        if self.stored != Some(position) {
            self.stored = Some(position);
            self.persist(POSITION_KEY, position);
        }
    }

    /// Ana pencerenin durumu ve ayarları; şarkı değiştiyse geçişi başlatır.
    fn sync(&mut self) {
        let Some(main) = self.main.upgrade() else {
            return;
        };
        let from = main.global::<Settings>();
        let to = self.ui.global::<Settings>();
        to.set_light_theme(from.get_light_theme());
        let theme = main.global::<crate::Theme>();
        let to_theme = self.ui.global::<crate::Theme>();
        to_theme.set_kind(theme.get_kind());
        to_theme.set_siyah(theme.get_siyah());
        to_theme.set_fixed_accent(theme.get_fixed_accent());
        to.set_light_mode(from.get_light_mode());
        to.set_motion_level(from.get_motion_level());
        to.set_text_scale(from.get_text_scale());
        to.set_japanese_font(from.get_japanese_font());
        let from = main.global::<Animations>();
        let to = self.ui.global::<Animations>();
        to.set_enabled(from.get_enabled());
        to.set_style(from.get_style());
        to.set_speed(from.get_speed());
        to.set_buttons(from.get_buttons());
        self.ui.set_volume(main.global::<AppState>().get_volume());

        let key = DATA.with_borrow(|d| d.feed.key.clone());
        if self.shown.as_deref() == Some(key.as_str()) {
            if self.step == 0 {
                self.push_all(&main);
            }
        } else if self.shown.is_none() || !self.ui.get_lively() {
            self.step_timer.stop();
            self.step = 0;
            self.ui.set_text_shown(true);
            self.ui.set_wave_up(true);
            self.shown = Some(key);
            self.push_all(&main);
            self.wait_for_cover();
        } else if self.step == 0 {
            // 0–120 dalga iner ve yazı solar.
            self.step = 1;
            self.ui.set_wave_up(false);
            self.ui.set_text_shown(false);
            self.next_step(120);
        }
    }

    fn next_step(&self, ms: u64) {
        self.step_timer
            .start(TimerMode::SingleShot, Duration::from_millis(ms), || {
                with_mini(Mini::run_step)
            });
    }

    /// Şarkı değişiminin basamakları: 120 kapak, zemin ve yeni metin; 180 yazı; 300 dalga.
    fn run_step(&mut self) {
        let Some(main) = self.main.upgrade() else {
            return;
        };
        match self.step {
            1 => {
                self.step = 2;
                self.shown = Some(DATA.with_borrow(|d| d.feed.key.clone()));
                self.push_all(&main);
                self.next_step(60);
            }
            2 => {
                self.step = 3;
                self.ui.set_text_shown(true);
                self.next_step(120);
            }
            3 => {
                self.step = 0;
                self.push_all(&main);
                self.ui.set_wave_up(true);
                self.wait_for_cover();
                // Geçiş sürerken şarkı yeniden değişmiş olabilir.
                queue_sync();
            }
            _ => {}
        }
    }

    /// Kapak hâlâ gelmediyse bir süre sonra kapaksız görünüme geçilir.
    fn wait_for_cover(&self) {
        if !self.cover_pending() {
            return;
        }
        self.step_timer
            .start(TimerMode::SingleShot, COVER_WAIT, || {
                with_mini(|m| {
                    if m.cover_pending() {
                        m.drop_cover();
                        m.push_colors();
                        m.push_wave();
                    }
                })
            });
    }

    /// Şarkının kapağı var ama görüntüsü daha gelmedi.
    fn cover_pending(&self) -> bool {
        DATA.with_borrow(|d| {
            let shown = self.shown.as_deref().unwrap_or_default();
            d.feed.has_art && !shown.is_empty() && d.cover.as_ref().is_none_or(|c| c.key != shown)
        })
    }

    /// Kapaksız görünüm: Flowy tonu, kapak yerinde dalga ya da işaret.
    fn drop_cover(&mut self) {
        self.seed = self.shown.clone().map(|k| (k, None));
        self.drawn_cover = None;
        self.ui.set_has_cover(false);
    }

    fn push_all(&mut self, main: &AppWindow) {
        let now = main.global::<AppState>().get_now();
        let has = DATA.with_borrow(|d| d.feed.has_track());
        let ui = &self.ui;
        ui.set_has_track(has);
        if has {
            // Oyun modunda da günceldir: yalnız konum ve görseller bekletilir.
            ui.set_track_title(now.title);
            ui.set_artist(now.artist);
        } else {
            ui.set_track_title(crate::i18n::t("Şu an bir şey çalmıyor").into());
            ui.set_artist(crate::i18n::t("Flowy’de bir şarkı başlat").into());
        }
        ui.set_liked(has && now.liked);
        self.push_cover();
        self.push_colors();
        self.push_wave();
        self.push_position();
    }

    fn push_cover(&mut self) {
        let scale = self.ui.window().scale_factor();
        let (w, h) = self.size.cover();
        let (w, h) = ((w * scale).round() as i32, (h * scale).round() as i32);
        if self.cover_pending() {
            // Eski kapak ve rengi yenisi gelene kadar birlikte durur; boyu tutmuyorsa kalkar.
            if self
                .drawn_cover
                .as_ref()
                .is_some_and(|c| (c.2, c.3) != (w, h))
            {
                self.drop_cover();
            }
            return;
        }
        let shown = self.shown.clone().unwrap_or_default();
        let pixels = DATA.with_borrow(|d| {
            let c = d.cover.as_ref().filter(|c| c.key == shown)?;
            c.pixels.clone()
        });
        let Some(pixels) = pixels else {
            self.drop_cover();
            return;
        };
        // Tohum şarkı başına bir kez: aynı kapağın keskin hâli gelince renk değişmez.
        if self
            .seed
            .as_ref()
            .is_none_or(|(k, s)| *k != shown || s.is_none())
        {
            let (sw, sh) = (pixels.width() as usize, pixels.height() as usize);
            self.seed = Some((shown.clone(), color::seed(pixels.as_bytes(), sw, sh)));
        }
        let id = (shown, pixels.width(), w, h);
        if self.drawn_cover.as_ref() == Some(&id) {
            return;
        }
        let Some(img) = crop_cover(&pixels, w as u32, h as u32) else {
            return;
        };
        let ui = &self.ui;
        // Aynı kapağın keskin hâli ya da yeni boyu yerinde değişir; yeni kapak çapraz geçer.
        let same = self.drawn_cover.as_ref().is_some_and(|c| c.0 == id.0);
        let layer_b = ui.get_cover_show_b() != (!same && ui.get_has_cover());
        if layer_b {
            ui.set_cover_b(img);
        } else {
            ui.set_cover_a(img);
        }
        ui.set_cover_show_b(layer_b);
        ui.set_has_cover(true);
        self.drawn_cover = Some(id);
    }

    fn push_colors(&mut self) {
        let seed = self.seed.as_ref().and_then(|(_, s)| s.as_ref());
        let mode = if self.ui.global::<Settings>().get_light_theme() {
            Mode::Paper
        } else {
            Mode::Color
        };
        let p = Palette::new(seed, mode);
        let colors = MiniColors {
            ground: rgb(p.ground),
            ink: rgb(p.ink),
            secondary: rgb(p.secondary),
            remaining: rgb(p.remaining()),
            played: rgb(p.played(seed)),
            hover: rgb(p.hover()),
            plate: rgb(color::mix(p.ground, p.ink, 0.08)),
            brand: rgb(p.brand),
            border: rgb(p.border()),
        };
        // Simsiyah: kapaktan renk yok, zemin siyah, kenar çizgisi açılır pencerelerinki.
        let theme = self.ui.global::<crate::Theme>();
        let (colors, border) = if theme.get_siyah() {
            let accent = theme.get_fixed_accent();
            let gray = |v| slint::Color::from_rgb_u8(v, v, v);
            (
                MiniColors {
                    ground: gray(0x00),
                    ink: slint::Color::from_rgb_u8(0xf2, 0xf1, 0xee),
                    secondary: slint::Color::from_rgb_u8(0xa8, 0xa7, 0xa4),
                    remaining: gray(0x5c),
                    played: accent,
                    hover: gray(0x14),
                    plate: gray(0x14),
                    brand: accent,
                    border: gray(0x33),
                },
                [0x33; 3],
            )
        } else {
            (colors, p.border())
        };
        #[cfg(windows)]
        if self.border != Some(border)
            && let Some(h) = hwnd(&self.ui)
        {
            native::border_color(h, border);
            self.border = Some(border);
        }
        #[cfg(not(windows))]
        let _ = border;
        self.ui.set_colors(colors);
    }

    /// Dalganın düzeni: şarkı, boy ya da ekran ölçeği değişince yollar yeniden istenir.
    fn push_wave(&mut self) {
        let shown = self.shown.as_deref().unwrap_or_default();
        let (peaks, loading) = DATA.with_borrow(|d| {
            let loading = d.feed.loading;
            let peaks = d
                .peaks
                .as_ref()
                .filter(|(k, p)| !loading && k == shown && p.iter().any(|v| *v > 0))
                .map(|(_, p)| p.clone());
            (peaks, loading)
        });
        self.ui.set_loading(loading);
        let scale = self.ui.window().scale_factor();
        let hanging = self.size == Size::Large && self.ui.get_has_cover() && peaks.is_some();
        let id = (
            peaks.as_ref().map_or(0, |p| Arc::as_ptr(p) as usize),
            self.size,
            scale.to_bits(),
            hanging,
        );
        if self.wave_id == Some(id) {
            return;
        }
        self.wave_id = Some(id);
        let (cw, ch) = self.size.cover();
        let cover_bars = peaks.as_ref().map(|p| wave::cover_bars(p, cw, ch));
        self.ui
            .set_cover_bars(cover_bars.unwrap_or_default().into());
        self.ui.set_has_wave(peaks.is_some());
        let (bars, base) = wave_layout(self.size, hanging, scale);
        WAVE.set(Wave {
            peaks,
            bars: Some(bars),
            scale,
            base: wave::snap(base, scale),
            hanging,
        });
        self.ui.set_wave_rev(self.ui.get_wave_rev().wrapping_add(1));
    }

    /// Konum, zaman ve yuva. Slint eşit değeri yeniden çizdirmez; oran da tam piksele
    /// yuvarlandığı için çizim yalnız bir çubuk ya da bir saniye değişince olur.
    fn push_position(&mut self) {
        DATA.with_borrow(|d| {
            let f = &d.feed;
            // Geçiş sırasında ekranda hâlâ eski şarkı vardır.
            if self.shown.as_deref() != Some(f.key.as_str()) {
                return;
            }
            let ui = &self.ui;
            let slot = f.slot(self.show_lyric);
            ui.set_slot_text(slot.text.into());
            ui.set_slot_lyric(slot.lyric);
            ui.set_slot_icon(match slot.icon {
                Icon::None => 0,
                Icon::Paused => 1,
                Icon::Offline => 2,
            });
            ui.set_strip_text(slot.strip.into());
            ui.set_is_playing(f.playing());
            ui.set_seekable(f.has_track() && f.duration_ms > 0 && !f.loading);
            let position = f.has_track().then(|| f.time_at(f.position_ms));
            ui.set_position_text(position.unwrap_or_default().into());
            let progress = f.progress();
            WAVE.with_borrow(|w| {
                let Some(b) = &w.bars else { return };
                ui.set_played_right(b.left(b.played(progress)));
                let px = (b.width * w.scale).round().max(1.0);
                ui.set_progress((progress * px).round() / px);
            });
        });
    }

    fn hide(&mut self) {
        // Ekran geçici olarak yokken pencere başka yere alınmış olabilir: yalnız kullanıcının
        // bıraktığı yer kayıtlıdır; hiç sürüklenmediyse ilk yer yazılır.
        self.save_first_position();
        self.opened = false;
        OPEN.with(|o| o.set(false));
        self.settings_timer.stop();
        self.step_timer.stop();
        self.size_timer.stop();
        self.step = 0;
        self.drag = None;
        self.shown = None;
        self.ui.set_covered(false);
        if let Some(main) = self.main.upgrade() {
            main.global::<AppState>().set_mini_open(false);
        }
        let _ = self.ui.hide();
    }

    fn save_first_position(&mut self) {
        if self.stored.is_none() {
            let r = window_rect(&self.ui);
            self.save_position((r.x, r.y));
        }
    }
}

// --- Açma ve kapama -------------------------------------------------------------------------

/// Mini pencereyi kapatır (ana pencere kapanırken de çağrılır).
pub fn close() {
    if !is_open() {
        return;
    }
    with_mini(Mini::hide);
    with_pages(|p| p.mini_closed());
}

/// Yalnız testler: pencere kurmadan açık/kapalı durumu.
#[cfg(test)]
pub(crate) fn set_open_for_test(open: bool) {
    OPEN.with(|o| o.set(open));
}

/// Çıkışta: konum her bırakışta zaten yazılır; hiç bırakılmadıysa burada yazılır.
pub fn flush_position() {
    with_mini(Mini::save_first_position);
}

pub fn install(main: &AppWindow, store: &Store, tx: Sender<StoreJob>) {
    let stored = store.get(POSITION_KEY);
    let size = Size::from_index(store.get(SIZE_KEY).unwrap_or(Size::default().index()));
    let show_lyric = store.get(LYRIC_KEY).unwrap_or(true);
    let weak = main.as_weak();
    main.global::<AppState>().on_toggle_mini(move || {
        if is_open() {
            close();
            return;
        }
        let Some(main) = weak.upgrade() else { return };
        if MINI.with_borrow(Option::is_none) {
            match build(&main, stored, size, show_lyric, &tx) {
                Ok(mini) => MINI.set(Some(mini)),
                Err(e) => return warn(e),
            }
        }
        open(&main);
    });
}

fn build(
    main: &AppWindow,
    stored: Option<(i32, i32)>,
    size: Size,
    show_lyric: bool,
    tx: &Sender<StoreJob>,
) -> Result<Mini, slint::PlatformError> {
    let ui = crate::backend::for_mini_window(|| {
        let ui = MiniPlayer::new()?;
        #[cfg(target_os = "linux")]
        ui.set_desktop_top(x11(main.window()));
        // Pencere bağdaştırıcısı ilk erişimde kurulur: pencere özellikleri o anda okunur.
        let _ = ui.window();
        Ok::<_, slint::PlatformError>(ui)
    })?;
    ui.set_size(size.index());
    wire(&ui, main);
    Ok(Mini {
        ui,
        main: main.as_weak(),
        tx: tx.clone(),
        opened: false,
        size,
        show_lyric,
        stored,
        settings_timer: Timer::default(),
        step_timer: Timer::default(),
        size_timer: Timer::default(),
        step: 0,
        shown: None,
        seed: None,
        drawn_cover: None,
        wave_id: None,
        border: None,
        drag: None,
    })
}

fn open(main: &AppWindow) {
    #[cfg(windows)]
    let focus =
        crate::window::win32_hwnd(main.window()).is_some_and(|h| native::opened_by_keyboard(h.0));
    #[cfg(not(windows))]
    let focus = false;
    MINI.with_borrow_mut(|m| {
        if let Some(m) = m {
            m.opened = true;
        }
    });
    OPEN.with(|o| o.set(true));
    let Some((ui, size, _)) = open_parts() else {
        return;
    };
    let exists = {
        use slint::winit_030::WinitWindowAccessor;
        ui.window().has_winit_window()
    };
    // Yer gösterimden önce verilir (pencere bir kez doğru yerde açılır).
    let stored = MINI.with_borrow(|m| m.as_ref().and_then(|m| m.stored));
    #[cfg(target_os = "linux")]
    let stored = stored.filter(|_| x11(main.window()));
    if let Some((r, _)) = geom::place(stored, size, &areas(Some(main))) {
        if exists {
            apply_rect(&ui, r);
        } else if !cfg!(target_os = "linux") || ui.get_desktop_top() {
            ui.window().set_position(PhysicalPosition::new(r.x, r.y));
        }
    }
    sync();
    if let Err(e) = ui.show() {
        warn(e);
        close();
        return;
    }
    main.global::<AppState>().set_mini_open(true);
    with_mini(|m| {
        m.settings_timer
            .start(TimerMode::Repeated, SETTINGS_EVERY, sync)
    });
    with_shell(|s| s.request_mini_cover());
    with_pages(|p| p.mini_opened());
    if exists {
        #[cfg(windows)]
        if focus && let Some(h) = hwnd(&ui) {
            native::focus(h);
        }
        return;
    }
    // Pencere olay döngüsünün sonraki turunda oluşur.
    let ready = slint::spawn_local(async move {
        use slint::winit_030::WinitWindowAccessor;
        match ui.window().winit_window().await {
            Ok(_) => window_ready(focus),
            Err(e) => warn(format!("mini oynatıcı penceresi hazır olmadı: {e}")),
        }
    });
    if let Err(e) = ready {
        warn(format!("mini oynatıcı penceresi hazırlanamadı: {e}"));
    }
}

/// Arayüz geri çağrılarını bağlar.
fn wire(ui: &MiniPlayer, main: &AppWindow) {
    ui.on_previous(|| with_shell(|s| s.send(AppCommand::Prev)));
    ui.on_next(|| with_shell(|s| s.send(AppCommand::Next)));
    ui.on_toggle_play(|| with_shell(|s| s.send(AppCommand::TogglePlay)));
    // Beğeni ana penceredeki kalple aynı yoldan gider.
    let weak = main.as_weak();
    ui.on_toggle_like(move || {
        if let Some(main) = weak.upgrade() {
            main.global::<AppState>().invoke_toggle_like();
        }
        queue_sync();
    });
    ui.on_open_main(open_main);
    ui.on_next_size(|| {
        if let Some((_, size, _)) = open_parts() {
            set_size(size.next());
        }
    });
    ui.on_close_mini(|| Timer::single_shot(Duration::ZERO, close));
    ui.on_menu(|| Timer::single_shot(Duration::ZERO, show_menu));
    ui.window().on_close_requested(|| {
        Timer::single_shot(Duration::ZERO, close);
        slint::CloseRequestResponse::KeepWindowShown
    });

    let weak = main.as_weak();
    ui.on_set_volume(move |v, commit| {
        let Some(main) = weak.upgrade() else { return };
        let app = main.global::<AppState>();
        if commit {
            app.invoke_commit_volume(v);
        } else {
            app.invoke_set_volume(v);
        }
        with_mini(|m| m.ui.set_volume(v));
    });
    let weak = main.as_weak();
    ui.on_nudge_volume(move |direction| {
        let Some(main) = weak.upgrade() else { return };
        let app = main.global::<AppState>();
        let v = view::nudge(app.get_volume(), direction);
        app.invoke_commit_volume(v);
        with_mini(|m| m.ui.set_volume(v));
    });

    ui.on_wave_pointer(|x| {
        with_mini(|m| {
            let Some(b) = WAVE.with_borrow(|w| w.bars) else {
                return;
            };
            m.ui.set_pointer_bar_x(b.left(b.at(x)));
            m.ui.set_pointer_bar_w(b.bar);
            let at = DATA.with_borrow(|d| {
                let ms = d.feed.at(b.progress_at(x));
                if m.size == Size::Strip {
                    crate::bridge::format_ms(ms)
                } else {
                    d.feed.time_at(ms).into()
                }
            });
            m.ui.set_pointer_text(at);
        })
    });
    let weak = main.as_weak();
    let seek = Rc::new(move |ms: u64| {
        let Some(main) = weak.upgrade() else { return };
        main.global::<AppState>()
            .invoke_seek(ms.min(i32::MAX as u64) as i32);
        // Çekirdek onaylayana kadar eski konuma sıçramasın.
        DATA.with_borrow_mut(|d| d.feed.position_ms = ms);
        with_mini(Mini::push_position);
    });
    let to = seek.clone();
    ui.on_wave_seek(move |x| {
        if let Some(b) = WAVE.with_borrow(|w| w.bars) {
            to(DATA.with_borrow(|d| d.feed.at(b.progress_at(x))));
        }
    });
    ui.on_seek_step(move |seconds| {
        let target = DATA.with_borrow(|d| {
            let f = &d.feed;
            (f.has_track() && f.duration_ms > 0 && !f.loading).then(|| {
                f.position_ms
                    .saturating_add_signed(i64::from(seconds) * 1000)
                    .min(f.duration_ms)
            })
        });
        if let Some(ms) = target {
            seek(ms);
        }
    });

    ui.on_drag_begin(|x, y| with_mini(|m| m.drag = Some((x, y))));
    ui.on_drag_move(drag_move);
    ui.on_drag_end(drag_end);

    ui.on_wave_path(|_, rise| {
        WAVE.with_borrow(|w| {
            let (Some(p), Some(b)) = (&w.peaks, &w.bars) else {
                return Default::default();
            };
            b.path(&wave_heights(w, p, b, rise), w.base, w.hanging)
                .into()
        })
    });
    ui.on_edge_path(|_, rise| {
        WAVE.with_borrow(|w| {
            let (Some(p), Some(b)) = (&w.peaks, &w.bars) else {
                return Default::default();
            };
            b.edge(&wave_heights(w, p, b, rise), w.base, 233.0).into()
        })
    });
}

fn wave_heights(w: &Wave, peaks: &[u8], bars: &Bars, rise: f32) -> Vec<f32> {
    let (height, min) = if w.hanging { (28.0, 3.0) } else { (18.0, 2.0) };
    bars.heights(peaks, height, min, rise, w.scale)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_position_must_land_on_a_connected_monitor() {
        let monitors = [(0, 0, 1920, 1080), (1920, 0, 1280, 1024)];
        assert!(visible_on(&monitors, 100, 100));
        assert!(visible_on(&monitors, 2000, 50));
        // Ayrılmış ikinci monitörün koordinatı: yalnız birincisi kalınca geçersiz.
        assert!(!visible_on(&monitors[..1], 2000, 50));
        // Ekranın dışına taşan ya da yalnız kenarı görünen konum.
        assert!(!visible_on(&monitors[..1], 1900, 100));
        assert!(!visible_on(&monitors[..1], 100, 1070));
        assert!(!visible_on(&monitors[..1], -400, 100));
        assert!(!visible_on(&[], 0, 0));
    }

    #[test]
    fn covers_are_cropped_to_the_exact_pixel_size() {
        let mut px = SharedPixelBuffer::<Rgba8Pixel>::new(160, 90);
        for (i, p) in px.make_mut_slice().iter_mut().enumerate() {
            // Soldaki kırmızı şerit ortadan kırpılınca görünmez.
            *p = if i % 160 < 30 {
                Rgba8Pixel::new(255, 0, 0, 255)
            } else {
                Rgba8Pixel::new(0, 0, 255, 255)
            };
        }
        let img = crop_cover(&px, 104, 104).unwrap();
        assert_eq!((img.size().width, img.size().height), (104, 104));
        let out = img.to_rgba8().unwrap();
        assert!(out.as_slice().iter().all(|p| p.r < 40 && p.b > 200));
        let wide = crop_cover(&px, 280, 232).unwrap();
        assert_eq!((wide.size().width, wide.size().height), (280, 232));
        assert!(crop_cover(&px, 0, 10).is_none());
    }

    #[test]
    fn feeding_a_closed_player_only_stores_data() {
        on_cover("yt:a", None);
        on_lyric(2, || Some("söz".into()));
        assert!(!is_open());
        DATA.with_borrow(|d| {
            assert_eq!(d.feed.lyric.as_deref(), Some("söz"));
            assert!(d.cover.as_ref().is_some_and(|c| c.pixels.is_none()));
        });
        // Enstrümantal bölüm satır sayılmaz.
        on_lyric(3, || Some("…".into()));
        DATA.with_borrow(|d| assert_eq!(d.feed.lyric, None));
        // Büyük kapağın yerine küçüğü geçmez.
        let big = SharedPixelBuffer::<Rgba8Pixel>::new(544, 544);
        let small = SharedPixelBuffer::<Rgba8Pixel>::new(128, 128);
        on_cover("yt:a", Some(&big));
        on_cover("yt:a", Some(&small));
        on_cover("yt:a", None);
        DATA.with_borrow(|d| {
            let c = d.cover.as_ref().unwrap();
            assert_eq!(c.pixels.as_ref().unwrap().width(), 544);
        });
    }
}
