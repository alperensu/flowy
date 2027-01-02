//! Çekirdek (`CoreEvent`) ile Slint `AppState` arasındaki köprü.
//!
//! Saf eşlemeler (`format_ms`, `now_playing_view`, `NavStack`, `sleep_label`) test edilir;
//! `Shell` UI iş parçacığında yaşar ve olayları arayüz özelliklerine uygular.

use crate::i18n::{t, tf, tn};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use flowy_audio::PlaybackState;
use flowy_core::{
    AppCommand, ControllerHandle, CoreEvent, NowPlaying, QueueSource, RepeatMode, ShuffleMode,
    local_playlist_id, track_key,
};
use flowy_plugin_api::Track;
use slint::{ComponentHandle, Image, Model, ModelRc, SharedString, VecModel};

use crate::images::{DEFAULT_ACCENT, ImageKind, ImageLoader, ImageResult};
use crate::{AppState, AppWindow, NowPlayingView, NowState, Page, QueueItem, SidebarItem};

/// Süre metni: `"3:05"`, bir saat ve üstünde `"1:02:03"`.
pub fn format_ms(ms: u64) -> SharedString {
    let total = ms / 1000;
    let (h, m, s) = (total / 3600, (total % 3600) / 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}").into()
    } else {
        format!("{m}:{s:02}").into()
    }
}

/// Süresi bilinmeyen şarkı için gösterilen metin.
pub const UNKNOWN_DURATION: &str = "–:––";

fn repeat_index(r: RepeatMode) -> i32 {
    match r {
        RepeatMode::Off => 0,
        RepeatMode::All => 1,
        RepeatMode::One => 2,
    }
}

/// Bir sonraki tekrar kipi: kapalı → tümü → tek → kapalı.
pub fn next_repeat(index: i32) -> RepeatMode {
    match index {
        0 => RepeatMode::All,
        1 => RepeatMode::One,
        _ => RepeatMode::Off,
    }
}

/// `NowPlaying` → arayüz yapısı.
pub fn now_playing_view(np: &NowPlaying) -> NowPlayingView {
    let mut v = NowPlayingView {
        playing: np.state == PlaybackState::Playing,
        shuffle: np.shuffle,
        shuffle_mode: ShuffleMode::from_flags(np.shuffle, np.smart).index(),
        smart_status: np.smart_status.index(),
        can_add_rec: matches!(&np.source, Some(QueueSource::Playlist(k)) if local_playlist_id(k).is_some()),
        repeat: repeat_index(np.repeat),
        volume: np.volume,
        liked: np.liked,
        recommended: np.recommended,
        duration_text: format_ms(0),
        ..Default::default()
    };
    if let Some(t) = &np.track {
        v.has_track = true;
        v.track_key = track_key(t).into();
        // Yalnız bilgisayarın beğendiği şarkı da dolu kalple görünür (Android).
        v.liked = crate::pages::library::heart_filled(&track_key(t), np.liked);
        v.title = crate::pages::ui_text(&t.title);
        v.artist = crate::pages::ui_text(&t.artist_line());
        v.artists = crate::pages::artist_links(&t.artists);
        v.artist_id = t
            .artists
            .iter()
            .find_map(|a| a.id.clone())
            .unwrap_or_default()
            .into();
        match t.duration_ms {
            Some(d) => {
                v.duration_ms = d.min(i32::MAX as u64) as i32;
                v.duration_text = format_ms(d);
            }
            None => v.duration_text = UNKNOWN_DURATION.into(),
        }
    }
    v
}

/// Uyku zamanlayıcısı göstergesi: kalan dakika yukarı yuvarlanır; bilinmiyorsa boş.
pub fn sleep_label(remaining_ms: Option<u64>) -> String {
    match remaining_ms {
        Some(ms) if ms > 0 => tf("{n} dk", &[("n", &ms.div_ceil(60_000))]),
        _ => String::new(),
    }
}

/// Uyku zamanlayıcısının göstergesi: çekirdeğin bildirdiği tür ve ilerleme durumundan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SleepView {
    /// Süre metni (dakika sayacı ya da parçanın kalanı); zamanlayıcı yoksa boş.
    pub text: String,
    /// "Parça bitince" kipi: telefon süre yerine bu kipi gösterir.
    pub end_of_track: bool,
    /// Arayüz kalan süreyi kendi azaltmalı mı (yalnız çalarken akan dakika sayacı).
    pub ticking: bool,
}

/// `rem`: çekirdeğin kalan süresi; `end_of_track`/`running` çekirdekten açıkça gelir.
pub fn sleep_view(rem: Option<u64>, end_of_track: bool, running: bool) -> SleepView {
    SleepView {
        text: sleep_label(rem),
        end_of_track: rem.is_some() && end_of_track,
        ticking: rem.is_some_and(|ms| ms > 0) && running && !end_of_track,
    }
}

/// Geri yığınının (başlangıç sayfası dahil) ve ileri yığınının üst sınırı.
const NAV_LIMIT: usize = 50;

/// Gezinme geçmişi: geri yığını (sonuncusu geçerli sayfa) ve ileri yığını. Geri gitmek
/// geçerli sayfayı ileri yığınına koyar; yeni bir sayfaya gitmek ileri yığınını temizler
/// (tarayıcıdaki gibi). Başlangıç sayfası her zaman ana sayfadır.
pub struct NavStack {
    stack: Vec<(Page, String)>,
    forward: Vec<(Page, String)>,
}

impl Default for NavStack {
    fn default() -> Self {
        Self::new()
    }
}

impl NavStack {
    pub fn new() -> NavStack {
        NavStack {
            stack: vec![(Page::Home, String::new())],
            forward: Vec::new(),
        }
    }

    pub fn current(&self) -> (Page, String) {
        self.stack
            .last()
            .cloned()
            .unwrap_or((Page::Home, String::new()))
    }

    pub fn can_go_back(&self) -> bool {
        self.stack.len() > 1
    }

    pub fn can_go_forward(&self) -> bool {
        !self.forward.is_empty()
    }

    /// Yeni rotaya gider ve ileri yığınını temizler. Aynı rotaya tekrar gitmek hiçbir şeyi
    /// değiştirmez (yığın büyümez, ileri geçmiş korunur).
    pub fn push(&mut self, page: Page, id: &str) {
        if self.current() == (page, id.to_string()) {
            return;
        }
        self.forward.clear();
        self.stack.push((page, id.to_string()));
        if self.stack.len() > NAV_LIMIT {
            self.stack.remove(1);
        }
    }

    /// Bir önceki rotaya döner (geçerli rota ileri yığınına geçer); yığın tek öğeliyse `None`.
    pub fn back(&mut self) -> Option<(Page, String)> {
        if !self.can_go_back() {
            return None;
        }
        let left = self.stack.pop()?;
        self.forward.push(left);
        if self.forward.len() > NAV_LIMIT {
            self.forward.remove(0);
        }
        Some(self.current())
    }

    /// Geri gider ve bırakılan (artık geçersiz, ör. silinmiş) rotayı ileri yığınından da atar.
    pub fn back_discarding(&mut self) -> Option<(Page, String)> {
        let prev = self.back()?;
        self.forward.pop();
        Some(prev)
    }

    /// Geri gidilen rotaya yeniden ilerler; ileri yığını boşsa `None`.
    pub fn forward(&mut self) -> Option<(Page, String)> {
        let next = self.forward.pop()?;
        self.stack.push(next);
        if self.stack.len() > NAV_LIMIT {
            self.stack.remove(1);
        }
        Some(self.current())
    }
}

/// Ses kaydırıcısı sürüklenirken `SetVolume` en çok %1 adımda ya da 50 ms'de bir gönderilir;
/// bırakınca son değer her zaman gönderilir.
#[derive(Debug, Default)]
pub struct VolumeThrottle {
    last: Option<(f32, Instant)>,
}

impl VolumeThrottle {
    const STEP: f32 = 0.01;
    const INTERVAL: Duration = Duration::from_millis(50);

    pub fn should_send(&mut self, v: f32, now: Instant) -> bool {
        let send = match self.last {
            None => true,
            Some((lv, lt)) => {
                (v - lv).abs() >= Self::STEP || now.duration_since(lt) >= Self::INTERVAL
            }
        };
        if send {
            self.last = Some((v, now));
        }
        send
    }
}

/// Konum olayları 10/sn gelir; ilerleme çubuğu (bulanık çalar çubuğunun içinde) en çok
/// 250 ms'de bir yeniden çizilir. Geri atlama (seek, yeni şarkı) ve büyük ileri atlama hemen.
#[derive(Debug, Default)]
pub struct PositionThrottle {
    last: Option<u64>,
}

impl PositionThrottle {
    const STEP_MS: u64 = 250;

    pub fn should_update(&mut self, ms: u64) -> bool {
        let update = match self.last {
            None => true,
            Some(l) => ms < l || ms - l >= Self::STEP_MS,
        };
        if update {
            self.last = Some(ms);
        }
        update
    }

    pub fn reset(&mut self) {
        self.last = None;
    }
}

const TOAST_MS: u64 = 3500;

/// Zemin çapraz geçiş süresi (background.slint `Motion.slow` ile aynı).
/// Kaydedilen kuyruğun en çok şarkı sayısı.
pub const SAVED_QUEUE_MAX: usize = 500;

/// Kapanışta kaydedilen, açılışta duraklatılmış olarak geri yüklenen kuyruk.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SavedQueue {
    /// Çalan şarkı ilk sırada, ardından sıradakiler (çalma sırasıyla).
    pub tracks: Vec<Track>,
    /// `pages::settings::source_to_string`.
    pub source: String,
    pub position_ms: u64,
    /// `tracks` ile satır satır: kaynağın kendi şarkısı (elle eklenen değil). Eski kayıtta yoktur;
    /// o zaman hiçbiri kaynağa sayılmaz.
    #[serde(default)]
    pub from_source: Vec<bool>,
}

/// Kayıtlı kuyruğun ayrıştırılmadan önceki en büyük boyutu.
pub const SAVED_QUEUE_MAX_BYTES: usize = 512 * 1024;
/// Parça alanlarının en büyük uzunlukları (bozuk ya da elle büyütülmüş kayıtlara karşı).
const ID_MAX: usize = 256;
const TEXT_MAX: usize = 1024;

impl SavedQueue {
    /// Çekirdeğin gerçek kuyruğundan (önizleme sırasında saklanan kuyruk) kayıt.
    pub fn from_snapshot(s: flowy_core::QueueSnapshot) -> SavedQueue {
        let mut tracks = s.tracks;
        tracks.truncate(SAVED_QUEUE_MAX);
        let mut from_source = s.from_source;
        from_source.truncate(SAVED_QUEUE_MAX);
        SavedQueue {
            from_source,
            tracks,
            source: crate::pages::settings::source_to_string(&s.source),
            position_ms: s.position_ms,
        }
    }

    /// Geri yüklemeden önce: sınırı aşan alanları olan parçalar atılır, liste kısaltılır.
    pub fn sanitized(mut self) -> SavedQueue {
        let ok = |t: &Track| {
            t.id.len() <= ID_MAX
                && t.provider.len() <= ID_MAX
                && t.title.len() <= TEXT_MAX
                && t.artists.len() <= 32
                && t.artists.iter().all(|a| a.name.len() <= TEXT_MAX)
                && t.thumbnails.len() <= 16
                && t.thumbnails.iter().all(|th| th.url.len() <= 2048)
        };
        // İşaretler kalan şarkılarla satır satır kalır; uzunluklar tutmuyorsa hiçbiri sayılmaz.
        if self.from_source.len() == self.tracks.len() {
            let mut keep = self.tracks.iter().map(ok);
            self.from_source.retain(|_| keep.next().unwrap_or(false));
        } else {
            self.from_source.clear();
        }
        self.tracks.retain(ok);
        self.tracks.truncate(SAVED_QUEUE_MAX);
        self.from_source.truncate(SAVED_QUEUE_MAX);
        if self.source.len() > TEXT_MAX {
            self.source = "single".into();
        }
        self
    }
}

/// Görünüm ve ses tercihleri (Ayarlar'dan canlı değişir).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShellPrefs {
    pub background_px: Option<u32>,
    /// Sabit vurgu rengi; `None` ise kapaktan.
    pub accent_fixed: Option<(u8, u8, u8)>,
    pub pause_on_mute: bool,
}

impl Default for ShellPrefs {
    fn default() -> ShellPrefs {
        ShellPrefs {
            background_px: crate::prefs::PerfSettings::default().background_px(),
            accent_fixed: None,
            pause_on_mute: false,
        }
    }
}

/// Kapak zemini kapalıyken tam ekran sözler için istenen bulanık zeminin boyutu.
const FULLSCREEN_BG_PX: u32 = 400;

/// Sıra panelinin satırlarını günceller: açık panelde kaydırma ve görünen şarkılar yerinde kalır.
pub(crate) fn show_queue(s: &crate::AppState, old: &[Track], new: &[Track], items: Vec<QueueItem>) {
    let keys = |v: &[Track]| v.iter().map(track_key).collect::<Vec<_>>();
    if crate::pages::row_sync::sync(&s.get_queue(), keys(old), items.clone(), keys(new)).is_none() {
        s.set_queue(ModelRc::new(VecModel::from(items)));
    }
}

/// UI iş parçacığındaki köprü durumu.
struct UndoToast {
    until: Instant,
    text: String,
    action: Box<dyn FnOnce()>,
    /// Queue revision the toast's undo is valid for (queue undo toasts only).
    queue_revision: Option<u64>,
    /// Queue removal operation this toast undoes.
    queue_op: Option<u64>,
}

pub struct Shell {
    queue_selection: crate::selection::Selection,
    queue_size: usize,
    queue_revision: u64,
    queue_tracks: Vec<Track>,
    queue_manual: usize,
    /// Sıradakiler satır satır: akıllı karıştırma önerisi mi.
    queue_recommended: Vec<bool>,
    /// Kuyruk arama kutusundaki metin (kuyruğu değiştirmez, satırları gizler).
    queue_filter: String,
    /// Gönderilmiş toplu silmelerin işlem kimlikleri. "Geri al" yalnız çekirdeğin o işlem için
    /// `QueueRemoved` onayıyla gösterilir; `QueueRemoveRejected` kimliği atar.
    pending_queue_ops: std::collections::HashSet<u64>,
    next_queue_op: u64,
    ui: slint::Weak<AppWindow>,
    pub handle: Option<ControllerHandle>,
    track: Option<Track>,
    key: String,
    nav: NavStack,
    images: Option<ImageLoader>,
    muted_volume: f32,
    toast_seq: u64,
    undo_toasts: Vec<UndoToast>,
    lyrics_previous_fullscreen: bool,
    sleep_deadline: Option<Instant>,
    sleep_timer: slint::Timer,
    /// Çekirdeğin bildirdiği uyku zamanlayıcısı türü ve akış durumu (`SleepTimerMode`).
    sleep_eot: bool,
    sleep_running: bool,
    bg_has_image: bool,
    /// Son zemin geçişinin başladığı an; geçiş sürerken gelen görüntü bekletilir.
    bg_flip_at: Option<Instant>,
    /// Bekletilen zemin ve ait olduğu şarkı anahtarı.
    bg_pending: Option<(String, Image)>,
    /// Bekleyen zemin geçişi; küçültülünce durur, geri gelince uygulanır.
    bg_timer: slint::Timer,
    /// Çalan şarkının zemini istendi ve henüz gösterilmedi: kapak vurgusu onu bekler.
    bg_expected: bool,
    /// Kapak katmanı geçişi (zeminle aynı kural: geçiş sürerken görünür katman değişmez).
    cover_flip_at: Option<Instant>,
    cover_pending: Option<(String, Image, (u8, u8, u8))>,
    cover_timer: slint::Timer,
    /// Zemini gelmemiş şarkının kapak vurgusu (şarkı anahtarıyla).
    accent_pending: Option<(String, (u8, u8, u8))>,
    /// Pencere simge durumunda.
    minimized: bool,
    volume_throttle: VolumeThrottle,
    position_throttle: PositionThrottle,
    position_second: Option<u64>,
    /// Oyun modu: konum ve kapak/zemin geçişleri arayüze yazılmaz (son değer tutulur).
    quiet: bool,
    quiet_position: Option<(u64, Option<u64>)>,
    prefs: ShellPrefs,
    /// Sessize alma çalmayı duraklattı: ses açılınca sürdürülür.
    paused_by_mute: bool,
    playing: bool,
    /// Kuyruk kaydı için: çalan kaynağın kimliği, sıradakiler ve son konum.
    source: Option<QueueSource>,
    recommended: bool,
    /// Kapağın vurgusu (sabit vurgu kapatılınca geri dönmek için).
    cover_accent: (u8, u8, u8),
    /// Vurgu rengi geçişi (şarkı değişince).
    accent_tween: crate::accent_tween::AccentTween,
}

thread_local! {
    static SHELL: RefCell<Option<Rc<RefCell<Shell>>>> = const { RefCell::new(None) };
}

/// UI iş parçacığından köprüye erişim (başka iş parçacığından `invoke_from_event_loop` içinde çağrılır).
pub fn with_shell(f: impl FnOnce(&mut Shell)) {
    let shell = SHELL.with(|s| s.borrow().clone());
    if let Some(shell) = shell {
        f(&mut shell.borrow_mut());
    }
}

/// Başka bir iş parçacığından köprüye iş gönderir.
pub fn post(f: impl FnOnce(&mut Shell) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || with_shell(f));
}

impl Shell {
    pub fn install(ui: &AppWindow) {
        let shell = Shell {
            queue_selection: Default::default(),
            queue_size: 0,
            queue_revision: 0,
            queue_tracks: Vec::new(),
            queue_manual: 0,
            queue_recommended: Vec::new(),
            queue_filter: String::new(),
            pending_queue_ops: std::collections::HashSet::new(),
            next_queue_op: 0,
            ui: ui.as_weak(),
            handle: None,
            track: None,
            key: String::new(),
            nav: NavStack::new(),
            images: None,
            muted_volume: if cfg!(target_os = "android") {
                0.3
            } else {
                0.6
            },
            toast_seq: 0,
            undo_toasts: Vec::new(),
            lyrics_previous_fullscreen: false,
            sleep_deadline: None,
            sleep_timer: slint::Timer::default(),
            sleep_eot: false,
            sleep_running: false,
            bg_has_image: false,
            bg_flip_at: None,
            bg_pending: None,
            bg_timer: slint::Timer::default(),
            bg_expected: false,
            cover_flip_at: None,
            cover_pending: None,
            cover_timer: slint::Timer::default(),
            accent_pending: None,
            minimized: false,
            volume_throttle: VolumeThrottle::default(),
            position_throttle: PositionThrottle::default(),
            position_second: None,
            quiet: false,
            quiet_position: None,
            prefs: ShellPrefs::default(),
            paused_by_mute: false,
            playing: false,
            source: None,
            recommended: false,
            cover_accent: DEFAULT_ACCENT,
            accent_tween: crate::accent_tween::AccentTween::new(DEFAULT_ACCENT),
        };
        SHELL.with(|s| *s.borrow_mut() = Some(Rc::new(RefCell::new(shell))));
    }

    /// Görsel önbelleğinin disk sınırını canlı değiştirir.
    pub fn set_image_disk_limit(&self, bytes: u64) {
        // Kilit ekranı kapakları da aynı bütçeyi izler (Android; başka yerde etkisiz).
        crate::session_cover::set_disk_limit(bytes);
        if let Some(images) = &self.images {
            images.set_disk_limit(bytes);
        }
    }

    pub fn set_images(&mut self, loader: ImageLoader) {
        self.images = Some(loader);
    }

    /// Tercihleri uygular: kapak zemini açılınca çalan şarkının zemini istenir, kapanınca
    /// zemin söner; vurgu hemen değişir.
    pub fn set_prefs(&mut self, prefs: ShellPrefs) {
        let old = std::mem::replace(&mut self.prefs, prefs);
        if !prefs.pause_on_mute {
            self.paused_by_mute = false;
        }
        if old.background_px != prefs.background_px {
            self.bg_pending = None;
            if let Some(px) = prefs.background_px {
                if let (Some(t), Some(loader)) = (self.track.clone(), &self.images)
                    && let Some(bg) = t.best_thumbnail(px)
                {
                    loader.request(&self.key, &bg.url, ImageKind::Background(px));
                    self.bg_expected = true;
                }
            } else {
                self.bg_has_image = false;
                self.bg_pending = None;
                self.state(|s| s.set_has_bg(false));
                self.release_accent();
            }
        }
        if old.accent_fixed != prefs.accent_fixed {
            self.apply_accent();
        }
    }

    pub fn prefs(&self) -> ShellPrefs {
        self.prefs
    }

    fn apply_accent(&self) {
        let c = self.prefs.accent_fixed.unwrap_or(self.cover_accent);
        if let Some(ui) = self.ui.upgrade() {
            let theme = ui.global::<crate::Theme>();
            theme.set_accent_fallback(self.prefs.accent_fixed.is_none() && c == DEFAULT_ACCENT);
            // Simsiyah vurguyu kapaktan almaz: sabit seçim, yoksa Mercan.
            let (fr, fg, fb) = self.prefs.accent_fixed.unwrap_or(DEFAULT_ACCENT);
            theme.set_fixed_accent(slint::Color::from_rgb_u8(fr, fg, fb));
            let (r, g, b) = self.cover_accent;
            theme.set_cover_color(slint::Color::from_rgb_u8(r, g, b));
            crate::accent_tween::set_board(&ui, self.cover_accent);
            // Vurgu rengi yeni kapağa akar; hareket kapalıyken ya da pencere küçükken anında.
            let span = std::time::Duration::from_millis(
                ui.global::<crate::Animations>().get_background_ms().max(0) as u64,
            );
            self.accent_tween
                .go(&ui, c, span, self.minimized || self.quiet);
        }
    }

    fn set_cover_accent(&mut self, c: (u8, u8, u8)) {
        self.cover_accent = c;
        self.apply_accent();
    }

    /// Kapak vurgusu (ortam ışığı) ait olduğu bulanık zeminle birlikte değişir: zemin bekleniyorsa
    /// vurgu da bekler, böylece eski zemin yeni şarkının tonunu almaz.
    fn offer_accent(&mut self, key: &str, c: (u8, u8, u8)) {
        if self.bg_expected {
            self.accent_pending = Some((key.to_string(), c));
        } else {
            self.accent_pending = None;
            self.set_cover_accent(c);
        }
    }

    /// Zemin gösterildi ya da artık beklenmiyor: bekleyen vurgu, hâlâ çalan şarkınınsa uygulanır.
    fn release_accent(&mut self) {
        self.bg_expected = false;
        if let Some((key, c)) = self.accent_pending.take()
            && key == self.key
        {
            self.set_cover_accent(c);
        }
    }

    /// Pencere küçültülünce bekleyen zemin ve kapak geçişleri durur; geri gelince uygulanır.
    pub fn set_minimized(&mut self, on: bool) {
        if self.minimized == on {
            return;
        }
        self.minimized = on;
        self.state(|s| s.set_window_minimized(on));
        if on {
            self.bg_timer.stop();
            self.cover_timer.stop();
        } else {
            self.flush_pending();
        }
    }

    fn show_position(&mut self, ms: u64, duration_ms: Option<u64>) {
        let update_bar = self.position_throttle.should_update(ms);
        let second = ms / 1000;
        let update_text = self.position_second != Some(second);
        if update_text {
            self.position_second = Some(second);
        }
        self.state(|s| {
            // Yalnız değişen özellikler yazılır: bulanık çalar çubuğu gereksiz yere
            // yeniden çizilmesin.
            if update_bar {
                s.set_position_ms(ms.min(i32::MAX as u64) as i32);
            }
            if update_text {
                s.set_position_text(format_ms(ms));
            }
            if let Some(d) = duration_ms {
                let mut now = s.get_now();
                let d32 = d.min(i32::MAX as u64) as i32;
                if now.has_track && now.duration_ms != d32 {
                    now.duration_ms = d32;
                    now.duration_text = format_ms(d);
                    s.set_now(now);
                }
            }
        });
    }

    /// Oyun modu: gerekmeyen yeniden çizimler durur (çalar çubuğu konumu, kapak ve zemin
    /// geçişleri). Kapanınca son konum ve bekleyen geçişler uygulanır. Sistem medya denetimleri
    /// (`system::apply`) etkilenmez.
    pub fn set_quiet(&mut self, on: bool) {
        if self.quiet == on {
            return;
        }
        self.quiet = on;
        if on {
            self.bg_timer.stop();
            self.cover_timer.stop();
            return;
        }
        if let Some((ms, duration_ms)) = self.quiet_position.take() {
            self.position_throttle.reset();
            self.show_position(ms, duration_ms);
        }
        if !self.minimized {
            self.flush_pending();
        }
    }

    /// Bellekteki çözülmüş görselleri bırakır (oyun modu). Bırakılan bayt.
    pub fn drop_image_memory(&self) -> usize {
        self.images.as_ref().map_or(0, ImageLoader::drop_memory)
    }

    /// Paylaşılan görsel önbelleğini başka bir iş parçacığında bırakan işlev.
    pub fn image_memory_releaser(&self) -> Option<Box<dyn Fn() -> usize + Send>> {
        self.images
            .as_ref()
            .map(|l| Box::new(l.memory_releaser()) as Box<dyn Fn() -> usize + Send>)
    }

    /// Bekleyen geçişler (eski şarkıya aitse atılır).
    fn flush_pending(&mut self) {
        if let Some((key, img, accent)) = self.cover_pending.take()
            && key == self.key
        {
            self.show_cover(key, img, accent);
        }
        if let Some((key, img)) = self.bg_pending.take()
            && key == self.key
        {
            self.show_background(key, img);
        }
    }

    fn state<R>(&self, f: impl FnOnce(&AppState<'_>) -> R) -> Option<R> {
        self.ui.upgrade().map(|ui| f(&ui.global::<AppState>()))
    }

    pub fn send(&self, cmd: AppCommand) {
        self.try_send(cmd);
    }

    pub(crate) fn try_send(&self, cmd: AppCommand) -> bool {
        if crate::listen_together::guest_blocks(&cmd) {
            return false;
        }
        let Some(handle) = &self.handle else {
            crate::warn("çekirdek hazır değil, komut atlandı");
            return false;
        };
        handle.try_send(cmd)
    }

    /// Kullanıcının seçimi olmayan komut (sessize alınca duraklatma): bekleyen çalma seçimi
    /// düşmez.
    fn send_automatic(&self, cmd: AppCommand) -> bool {
        if crate::listen_together::guest_blocks(&cmd) {
            return false;
        }
        self.handle
            .as_ref()
            .is_some_and(|h| h.try_send_automatic(cmd))
    }

    pub fn show_toast(&mut self, text: &str) {
        // Oyun sırasında bildirim gösterilmez (oyunun üstünde çizim ve dikkat dağıtma yok).
        if crate::game::ui_quiet() {
            crate::warn(format!("oyun modu: bildirim gösterilmedi: {text}"));
            return;
        }
        self.toast_seq += 1;
        let seq = self.toast_seq;
        self.state(|s| {
            s.set_toast_text(text.into());
            s.set_toast_art(Image::default());
            // Açık bildirimin yerine gelen bildirimin süre şeridi baştan başlar.
            s.set_toast_serial((seq % i32::MAX as u64) as i32);
            s.set_toast_shown(true);
        });
        slint::Timer::single_shot(Duration::from_millis(TOAST_MS), move || {
            with_shell(|sh| {
                if sh.toast_seq == seq {
                    sh.state(|s| s.set_toast_shown(false));
                }
            })
        });
    }

    pub fn show_undo_toast(&mut self, text: &str, undo: impl FnOnce() + 'static) {
        let duration = Duration::from_secs(7);
        self.undo_toasts.push(UndoToast {
            until: Instant::now() + duration,
            text: text.to_string(),
            action: Box::new(undo),
            queue_revision: None,
            queue_op: None,
        });
        self.publish_undo_toast();
        slint::Timer::single_shot(duration, || with_shell(Self::publish_undo_toast));
    }

    fn publish_undo_toast(&mut self) {
        let now = Instant::now();
        self.undo_toasts.retain(|toast| now < toast.until);
        self.state(|s| {
            if let Some(toast) = self.undo_toasts.last() {
                s.set_toast_undo_text(toast.text.as_str().into());
            }
            s.set_toast_undo_shown(!self.undo_toasts.is_empty());
        });
    }

    pub fn undo_toast(&mut self) {
        if let Some(toast) = self.undo_toasts.pop() {
            self.publish_undo_toast();
            if Instant::now() < toast.until {
                (toast.action)();
            }
        }
    }

    fn publish_queue_selection(&self) {
        self.state(|s| {
            s.set_queue_selected(ModelRc::new(VecModel::from(
                self.queue_selection.mask(self.queue_size),
            )));
            s.set_queue_selected_count(self.queue_selection.rows().len() as i32);
        });
    }

    pub fn select_queue_row(&mut self, index: usize, ctrl: bool, shift: bool) {
        self.queue_selection
            .click(index, self.queue_size, ctrl, shift);
        self.publish_queue_selection();
    }

    /// Kuyruk arama kutusu değişti: satırlar anında süzülür; seçim ve sürükleme sıfırlanır
    /// (gizli satırlar yanlışlıkla silinmesin).
    pub fn set_queue_filter(&mut self, text: &str) {
        let text: String = text.chars().take(100).collect();
        if text == self.queue_filter {
            return;
        }
        self.queue_filter = text;
        self.clear_queue_selection();
        self.publish_queue_filter();
    }

    fn publish_queue_filter(&self) {
        let active = crate::queue_tools::is_active(&self.queue_filter);
        let hidden = if active {
            crate::queue_tools::hidden_mask(&self.queue_filter, &self.queue_tracks)
        } else {
            Vec::new()
        };
        let matched = if active {
            hidden.iter().filter(|h| !**h).count()
        } else {
            self.queue_tracks.len()
        };
        self.state(|s| {
            s.set_queue_hidden(ModelRc::new(VecModel::from(hidden)));
            s.set_queue_filter_active(active);
            s.set_queue_match_count(matched as i32);
        });
    }

    /// "Kuyruğu liste olarak kaydet": çalan + sıradaki şarkılarla yeni yerel liste; ad sorulur.
    pub fn queue_save_list(&mut self) {
        let tracks = crate::queue_tools::list_tracks(
            self.track.as_ref(),
            &self.queue_tracks,
            &self.queue_recommended,
        );
        if tracks.is_empty() {
            self.show_toast(t("Kaydedilecek şarkı yok"));
            return;
        }
        crate::pages::controller::with_pages(|p| p.queue_list_dialog(tracks));
    }

    pub fn select_all_queue(&mut self) {
        // Süzgeç açıkken gizli satırlar da seçilirdi: Ctrl+A yok sayılır.
        if crate::queue_tools::is_active(&self.queue_filter) {
            return;
        }
        self.queue_selection.select_all(self.queue_size);
        self.publish_queue_selection();
    }

    pub fn clear_queue_selection(&mut self) {
        self.queue_selection.clear();
        self.publish_queue_selection();
    }

    pub fn delete_queue_selection(&mut self, fallback: usize) {
        let mut indices: Vec<_> = self.queue_selection.rows().iter().copied().collect();
        if indices.is_empty() && fallback < self.queue_size {
            indices.push(fallback);
        }
        if let Some(&first) = indices.first() {
            let remaining = self.queue_size - indices.len();
            self.next_queue_op += 1;
            let op_id = self.next_queue_op;
            if !self.try_send(AppCommand::RemoveUpcomingGroup {
                op_id,
                revision: self.queue_revision,
                indices,
            }) {
                return;
            }
            self.pending_queue_ops.insert(op_id);
            if let Some(ui) = self.ui.upgrade() {
                if remaining == 0 {
                    self.state(|s| s.invoke_restore_focus());
                } else {
                    let pages = ui.global::<crate::Pages>();
                    pages.invoke_defer_focus("queue".into(), first.min(remaining - 1) as i32);
                }
            }
        }
    }

    pub fn move_queue_edge(&self, index: usize, top: bool) {
        if crate::queue_tools::is_active(&self.queue_filter) {
            return;
        }
        let Some((rows, _)) = self.queue_drag_rows(index) else {
            return;
        };
        self.drop_queue_rows(rows, index, if top { 0 } else { self.queue_size });
    }
    pub fn move_queue_selection(&self, from: usize, to: usize) {
        let indices = if self.queue_selection.rows().contains(&from) {
            self.queue_selection.rows().iter().copied().collect()
        } else {
            vec![from]
        };
        self.send(AppCommand::MoveUpcomingGroup {
            revision: self.queue_revision,
            indices,
            from,
            to,
        });
    }

    /// Sürüklenmeye başlayan kuyruk satırı: seçimdeyse bütün seçim, değilse yalnız o satır
    /// (dizinler ve şarkılar). Satır artık yoksa `None`.
    pub fn queue_revision(&self) -> u64 {
        self.queue_revision
    }

    pub fn queue_drag_rows(&self, index: usize) -> Option<(Vec<usize>, Vec<Track>)> {
        if index >= self.queue_size {
            return None;
        }
        let rows: Vec<usize> = if self.queue_selection.rows().contains(&index) {
            self.queue_selection.rows().iter().copied().collect()
        } else {
            vec![index]
        };
        let tracks = rows
            .iter()
            .filter_map(|&i| self.queue_tracks.get(i).cloned())
            .collect();
        Some((rows, tracks))
    }

    /// Kuyruk satırları (`rows`, tutulan `from`) sürüklenip `gap` aralığına bırakıldı.
    pub fn drop_queue_rows(&self, rows: Vec<usize>, from: usize, gap: usize) {
        if let Some(to) = crate::drag::queue_target(self.queue_size, &rows, from, gap) {
            self.send(AppCommand::MoveUpcomingGroup {
                revision: self.queue_revision,
                indices: rows,
                from,
                to,
            });
        }
    }

    pub fn set_lyrics_fullscreen(&mut self, on: bool) {
        let Some(ui) = self.ui.upgrade() else { return };
        let now = ui.global::<NowState>();
        if now.get_fullscreen() == on || (on && self.track.is_none()) {
            return;
        }
        if on {
            self.lyrics_previous_fullscreen = ui.window().is_fullscreen();
            let px = self.prefs.background_px.unwrap_or(FULLSCREEN_BG_PX);
            if now.get_fullscreen_background().size().width == 0
                && let (Some(track), Some(loader)) = (&self.track, &self.images)
                && let Some(bg) = track.best_thumbnail(px)
            {
                loader.request(&self.key, &bg.url, ImageKind::Background(px));
            }
            self.state(|s| s.set_queue_open(false));
        }
        now.set_fullscreen(on);
        ui.window()
            .set_fullscreen(on || self.lyrics_previous_fullscreen);
        if !on {
            self.state(|s| s.invoke_restore_focus());
        }
    }

    // --- Yönlendirme ---

    fn apply_route(&mut self, going_back: bool) {
        if self.nav.current().0 != Page::NowPlaying {
            self.set_lyrics_fullscreen(false);
        }
        let (page, id) = self.nav.current();
        let back = self.nav.can_go_back();
        let forward = self.nav.can_go_forward();
        // Yılın özeti açık kaldığı sayfada beklemez (kenar çubuğu, palet ya da Alt+Sol ile çıkış).
        if let Some(ui) = self.ui.upgrade() {
            crate::year_story::close(&ui);
            // Kapak uçuşu eski ve yeni rotayı bilir; geri dönüşte karta geri uçar.
            let s = ui.global::<AppState>();
            ui.global::<crate::Flight>().invoke_route(
                s.get_page(),
                s.get_route_id(),
                page,
                id.as_str().into(),
                going_back,
            );
        }
        self.state(|s| {
            // Önce yön: yeni sayfa yuvası buna göre yukarıdan ya da aşağıdan gelir.
            s.set_nav_back(going_back);
            s.set_page(page);
            s.set_route_id(id.into());
            s.set_can_go_back(back);
            s.set_can_go_forward(forward);
        });
    }

    pub fn navigate(&mut self, page: Page, id: &str) {
        self.nav.push(page, id);
        self.apply_route(false);
    }

    pub fn go_back(&mut self) {
        if self.nav.back().is_some() {
            self.apply_route(true);
        }
    }

    pub fn go_forward(&mut self) {
        if self.nav.forward().is_some() {
            self.apply_route(false);
        }
    }

    /// Geri gider; geri yığını boşsa `page`/`id`'ye geçer (silinen sayfada kalınmaz).
    pub fn go_back_or(&mut self, page: Page, id: &str) {
        if self.nav.back_discarding().is_some() {
            self.apply_route(true);
        } else {
            self.navigate(page, id);
        }
    }

    // --- Ses ---

    /// Sürükleme sırasında: arayüz hemen, çekirdek kısılarak güncellenir.
    pub fn set_volume(&mut self, v: f32) {
        let v = v.clamp(0.0, 1.0);
        self.state(|s| s.set_volume(v));
        if self.volume_throttle.should_send(v, Instant::now()) {
            self.send(AppCommand::SetVolume(v));
        }
    }

    /// Bırakınca ya da sessize alınca: son değer her zaman gönderilir.
    pub fn commit_volume(&mut self, v: f32) {
        let v = v.clamp(0.0, 1.0);
        self.state(|s| s.set_volume(v));
        self.volume_throttle.should_send(v, Instant::now());
        self.send(AppCommand::SetVolume(v));
    }

    /// Sesi kapatır ya da önceki düzeye döndürür; yeni düzeyi verir.
    pub fn toggle_mute(&mut self) -> f32 {
        let cur = self.state(|s| s.get_volume()).unwrap_or(0.0);
        let next = if cur > 0.001 {
            self.muted_volume = cur;
            0.0
        } else {
            self.muted_volume.max(if cfg!(target_os = "android") {
                0.005
            } else {
                0.05
            })
        };
        self.commit_volume(next);
        if self.prefs.pause_on_mute {
            if next == 0.0 && self.playing {
                self.paused_by_mute = self.send_automatic(AppCommand::TogglePlay);
            } else if next > 0.0 && std::mem::take(&mut self.paused_by_mute) && !self.playing {
                self.send_automatic(AppCommand::TogglePlay);
            }
        }
        next
    }

    // --- Çalma denetimleri ---

    /// Çalan şarkının kalbi. Telefonda istek [`crate::likes`] yoluyla ortak hesaba da gidebilir;
    /// masaüstünde çekirdeğin kendi beğenisidir.
    pub fn toggle_like(&self) {
        let Some(tr) = &self.track else { return };
        if crate::account_edit::likes_use_account() {
            let tr = tr.clone();
            crate::pages::controller::post_pages(move |p| p.like_request(&tr));
            return;
        }
        if crate::pages::library::pc_only_liked(&track_key(tr)) {
            let msg = t("Bu beğeni bilgisayardan geliyor; kaldırmak için bilgisayarda kaldır")
                .to_string();
            post(move |sh| sh.show_toast(&msg));
            return;
        }
        self.try_send(AppCommand::ToggleLike(tr.clone()));
    }

    pub fn cycle_repeat(&self) {
        let cur = self.state(|s| s.get_now().repeat).unwrap_or(0);
        self.send(AppCommand::SetRepeat(next_repeat(cur)));
    }

    /// Çalma sürüyor mu (yeniden başlatmadan sonra sürdürmek için).
    pub fn is_playing(&self) -> bool {
        self.playing
    }

    /// Kuyruktaki önerilen satır `index`: listeye kalıcı ekler.
    pub fn accept_recommendation(&self, index: usize) {
        if self.queue_recommended.get(index) == Some(&true) {
            self.send(AppCommand::AcceptRecommendation {
                revision: self.queue_revision,
                index,
            });
        }
    }

    /// Kuyruktaki önerilen satır `index`: kuyruktan çıkarır ve bir daha önermez.
    pub fn reject_recommendation(&self, index: usize) {
        if let Some(t) = self.recommended_at(index) {
            self.send(AppCommand::RejectRecommendation(t));
        }
    }

    pub fn accept_current_recommendation(&self) {
        if self.recommended
            && let Some(t) = self.track.clone()
        {
            self.send(AppCommand::AcceptCurrentRecommendation {
                revision: self.queue_revision,
                track: t,
            });
        }
    }

    pub fn reject_current_recommendation(&self) {
        if self.recommended
            && let Some(t) = self.track.clone()
        {
            self.send(AppCommand::RejectCurrentRecommendation {
                revision: self.queue_revision,
                track: t,
            });
        }
    }

    fn recommended_at(&self, index: usize) -> Option<Track> {
        if self.queue_recommended.get(index).copied() == Some(true) {
            self.queue_tracks.get(index).cloned()
        } else {
            None
        }
    }

    /// Karıştır düğmesi ve Ctrl+S: Kapalı → Karıştır → Akıllı karıştır → Kapalı.
    pub fn toggle_shuffle(&self) {
        let smart_allowed = self
            .ui
            .upgrade()
            .is_none_or(|ui| ui.global::<crate::SettingsState>().get_smart_shuffle());
        self.send(AppCommand::CycleShuffle { smart_allowed });
    }

    pub fn seek(&mut self, ms: i32) {
        let ms = ms.max(0);
        if !self.try_send(AppCommand::Seek(ms as u64)) {
            return;
        }
        // Bırakınca eski konuma geri sıçramasın: hedef hemen gösterilir.
        self.position_throttle.reset();
        self.position_throttle.should_update(ms as u64);
        self.position_second = Some(ms as u64 / 1000);
        crate::pages::controller::with_pages(|p| p.seek_lyrics(ms as u64));
        self.state(|s| {
            s.set_position_ms(ms);
            s.set_position_text(format_ms(ms as u64));
        });
    }

    // --- Kenar çubuğu ---

    /// Kenar çubuğu kitaplığı: sabitlenenler, sonra tek karışık yakın tarihli liste. Yüklü kapaklar aynı
    /// adresli satırlara taşınır (yeniden yüklemede küçük resimler sönüp yeniden gelmez).
    pub fn set_sidebar(
        &self,
        pinned: Vec<SidebarEntry>,
        playlists: Vec<SidebarEntry>,
        folders: Vec<flowy_store::Folder>,
    ) {
        self.state(|s| {
            let old = s.get_library();
            let mut known: std::collections::HashMap<SharedString, Image> =
                std::collections::HashMap::new();
            for i in 0..old.row_count() {
                if let Some(r) = old.row_data(i)
                    && !r.art_url.is_empty()
                    && r.art.size().width > 0
                {
                    known.insert(r.art_url, r.art);
                }
            }
            let pinned_count = i32::try_from(pinned.len()).unwrap_or(i32::MAX);
            // Başta sabit duranlar (Beğenilenler, akıllı listeler): sürüklenmez, sıralanmaz.
            let fixed = pinned
                .iter()
                .take_while(|e| matches!(e.kind.as_str(), "liked" | "smart"))
                .count();
            let rows: Vec<SidebarItem> = pinned
                .into_iter()
                .chain(playlists)
                .map(|e| {
                    let mut item = SidebarItem::from(e);
                    if let Some(img) = known.get(&item.art_url) {
                        item.art = img.clone();
                    }
                    item
                })
                .collect();
            s.set_library_pinned(pinned_count);
            s.set_library_fixed(i32::try_from(fixed).unwrap_or(i32::MAX));
            s.set_library(ModelRc::new(VecModel::from(rows)));
        });
        if let Some(ui) = self.ui.upgrade() {
            crate::plakci::raf_klasorleri(folders);
            crate::plakci::raf_yenile(&ui);
        }
    }

    pub(crate) fn refresh_guest_badges(&self) {
        self.state(|s| {
            let model = s.get_queue();
            for (i, track) in self.queue_tracks.iter().enumerate() {
                if let Some(mut row) = model.row_data(i) {
                    let guest = crate::listen_together::guest_added(&track_key(track));
                    if row.guest != guest {
                        row.guest = guest;
                        model.set_row_data(i, row);
                    }
                }
            }
        });
    }

    // --- Çekirdek olayları ---

    pub fn apply(&mut self, ev: CoreEvent) {
        // Canlı LAN eşitleme: çalan bilgisi ve kitaplık değişikliği (yalnız bellek işi).
        crate::lan_live::on_core_event(&ev);
        // Mini oynatıcı oyun modunda da güncel kalır: kendi durumunu doğrudan olaylardan alır.
        #[cfg(not(target_os = "android"))]
        crate::mini_player::core_event(&ev);
        // Sayfalar (sözler, beğeni, çalan satır) ayrı durumda; Shell'e geri çağırmaz.
        crate::pages::controller::with_pages(|p| p.on_core_event(&ev));
        match ev {
            CoreEvent::GuestSuggestionResult { .. } => {} // PagesCtl already delivered this result.
            CoreEvent::NowPlaying(np) => self.on_now_playing(np),
            #[cfg(target_os = "linux")]
            CoreEvent::Seeked { .. } => {}
            CoreEvent::Position { ms, duration_ms } => {
                if self.quiet {
                    // Süre bilgisi kaybolmasın: son bilinen süre tutulur.
                    let keep = self.quiet_position.and_then(|(_, d)| d);
                    self.quiet_position = Some((ms, duration_ms.or(keep)));
                } else {
                    self.show_position(ms, duration_ms);
                }
            }
            CoreEvent::QueueChanged {
                tracks,
                manual,
                revision,
                recommended,
                ..
            } => {
                self.queue_size = tracks.len();
                self.queue_revision = revision;
                // A newer queue state makes an older queue undo toast obsolete.
                let before = self.undo_toasts.len();
                self.undo_toasts
                    .retain(|t| t.queue_revision.is_none_or(|r| r == revision));
                if self.undo_toasts.len() != before {
                    self.publish_undo_toast();
                }
                self.queue_manual = manual.min(tracks.len());
                let old_tracks = std::mem::replace(&mut self.queue_tracks, tracks.clone());
                self.queue_recommended = recommended.clone();
                self.clear_queue_selection();
                let items: Vec<QueueItem> = tracks
                    .iter()
                    .enumerate()
                    .map(|(i, t)| QueueItem {
                        recommended: recommended.get(i).copied().unwrap_or(false),
                        guest: crate::listen_together::guest_added(&flowy_core::track_key(t)),
                        title: crate::pages::ui_text(&t.title),
                        artist: crate::pages::ui_text(&t.artist_line()),
                        artists: crate::pages::artist_links(&t.artists),
                        art: Image::default(),
                        art_url: crate::pages::row_art_url(t),
                        duration: t.duration_ms.map(format_ms).unwrap_or_default(),
                    })
                    .collect();
                let manual = manual.min(items.len());
                self.state(|s| {
                    s.set_queue_model_tick(s.get_queue_model_tick().wrapping_add(1));
                    show_queue(s, &old_tracks, &tracks, items);
                    s.set_queue_manual(manual as i32);
                });
                self.publish_queue_filter();
            }
            CoreEvent::QueueRemoved { op_id, count } => {
                if self.pending_queue_ops.remove(&op_id) && count > 0 {
                    let text = if count == 1 {
                        t("1 şarkı kuyruktan çıkarıldı").to_string()
                    } else {
                        tn("{n} şarkı kuyruktan çıkarıldı", count)
                    };
                    let handle = self.handle.clone();
                    self.show_undo_toast(&text, move || {
                        let cmd = AppCommand::RestoreUpcomingGroup { op_id };
                        if !crate::listen_together::guest_blocks(&cmd)
                            && let Some(h) = handle
                        {
                            h.send(cmd);
                        }
                    });
                    let revision = self.queue_revision;
                    if let Some(toast) = self.undo_toasts.last_mut() {
                        toast.queue_revision = Some(revision);
                        toast.queue_op = Some(op_id);
                    }
                }
            }
            CoreEvent::QueueRemoveRejected { op_id } => {
                self.pending_queue_ops.remove(&op_id);
                // The undo is gone; drop its toast, if still shown.
                self.undo_toasts.retain(|t| t.queue_op != Some(op_id));
                self.publish_undo_toast();
            }
            // Sayfalar tarafında (pages::controller).
            CoreEvent::PlaylistChanged { .. } => {}
            CoreEvent::LikedChanged { key, liked } => {
                let art = self.ui.upgrade().and_then(|ui| {
                    let s = ui.global::<AppState>();
                    if liked && s.get_save_toast_key() == key.as_str() {
                        s.set_save_toast_key("".into());
                        Some(s.get_save_toast_art())
                    } else {
                        None
                    }
                });
                if let Some(art) = art {
                    self.show_toast(t("Beğenilenlere eklendi"));
                    self.state(|s| s.set_toast_art(art));
                }
                self.state(|s| {
                    let mut now = s.get_now();
                    if now.track_key == key.as_str() {
                        now.liked = crate::pages::library::heart_filled(key.as_str(), liked);
                        s.set_now(now);
                    }
                });
            }
            CoreEvent::RecommendationRejected(track) => {
                self.show_undo_toast(t("Bu öneri bir daha gösterilmeyecek"), move || {
                    crate::pages::controller::post_pages(move |p| p.undo_rejection(track));
                });
            }
            CoreEvent::Toast(msg) => self.show_toast(t(&msg)),
            CoreEvent::SleepTimerMode {
                end_of_track,
                running,
            } => {
                self.sleep_eot = end_of_track;
                self.sleep_running = running;
            }
            CoreEvent::SleepTimerChanged(rem) => self.on_sleep(rem),
            // Sözler sayfalar tarafında (pages::controller).
            CoreEvent::Lyrics(_) | CoreEvent::StreamInfo(_) => {}
            // İndirme hatası (ör. "Disk dolu") kullanıcıya bildirilir; ilerleme sayfalarda.
            CoreEvent::DownloadChanged(u) if u.state == flowy_core::DownloadState::Failed => {
                if let Some(msg) = &u.error {
                    self.show_toast(t(msg));
                }
            }
            // Satırlar, düğmeler ve kütüphane listesi sayfalarda (pages::controller) güncellenir.
            CoreEvent::DownloadChanged(_)
            | CoreEvent::DownloadRemoved { .. }
            | CoreEvent::DownloadCollectionsChanged
            | CoreEvent::OfflineReadyChanged
            | CoreEvent::OfflineChanged(_) => {}
            // Ses ayarları (ekolayzer, sessizliği atla): Ayarlar > Ses.
            // Akor olayları sayfalarda (pages::controller) işlenir.
            CoreEvent::Chords { .. } | CoreEvent::Peaks { .. } => {}
            CoreEvent::AudioSettings(s) => {
                if let Some(ui) = self.ui.upgrade() {
                    crate::audio_ui::apply_event(&ui, &s);
                }
            }
            // Flowy dinlenme sayacı: izin sürüyorsa arka planda gönderilir.
            CoreEvent::ListenCounted {
                artist_id,
                track_id,
                prepared_at,
            } => flowy_import::counter::submit(&artist_id, track_id.as_deref(), prepared_at),
            CoreEvent::SourcePlayed(source) => {
                crate::pages::controller::post_pages(move |p| p.on_source_played(&source));
            }
        }
    }

    fn on_now_playing(&mut self, np: NowPlaying) {
        let view = now_playing_view(&np);
        let key = view.track_key.to_string();
        self.track = np.track.clone();
        self.source = np.source.clone();
        self.recommended = np.recommended;
        let playing = np.state == PlaybackState::Playing;
        if playing && self.playing != playing {
            // Kullanıcı başka yoldan sürdürdü: ses açılınca yeniden basılmaz.
            self.paused_by_mute = false;
        }
        self.playing = playing;
        crate::pages::import::player_state(playing, np.state == PlaybackState::Stopped);
        let changed = key != self.key;
        self.key = key.clone();
        self.state(|s| {
            // Yerel olarak sürüklenen ses düzeyi çekirdeğin bildirdiğiyle eşitlenir.
            s.set_volume(np.volume);
            if changed {
                s.set_position_ms(0);
                s.set_position_text(format_ms(0));
            }
            s.set_now(view);
        });
        if !changed {
            return;
        }
        let fullscreen = self.ui.upgrade().is_some_and(|ui| {
            let now = ui.global::<NowState>();
            now.set_fullscreen_background(Image::default());
            now.get_fullscreen()
        });
        self.position_throttle.reset();
        self.position_second = Some(0);
        self.quiet_position = None;
        match np.track.as_ref() {
            Some(t) => self.request_images(&key, t, fullscreen),
            None => {
                self.set_lyrics_fullscreen(false);
                self.clear_images();
            }
        }
    }

    fn request_images(&mut self, key: &str, t: &Track, fullscreen: bool) {
        let Some(loader) = &self.images else { return };
        // Kapak gelene kadar eskisi kalmaz: yanlış şarkının kapağını göstermemek için soldurulur.
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<crate::Sinema>()
                .set_bekliyor(t.best_thumbnail(crate::images::COVER_PX).is_some());
        }
        self.state(|s| s.set_has_cover(false));
        self.cover_pending = None;
        self.accent_pending = None;
        match t.best_thumbnail(crate::images::COVER_PX) {
            Some(cover) => {
                loader.request(key, &cover.url, ImageKind::Cover);
                if let Some(px) = self.prefs.background_px
                    && let Some(bg) = t.best_thumbnail(px)
                {
                    loader.request(key, &bg.url, ImageKind::Background(px));
                    self.bg_expected = true;
                } else {
                    if fullscreen && let Some(bg) = t.best_thumbnail(FULLSCREEN_BG_PX) {
                        loader.request(key, &bg.url, ImageKind::Background(FULLSCREEN_BG_PX));
                    }
                    self.bg_has_image = false;
                    self.bg_pending = None;
                    self.bg_expected = false;
                    self.state(|s| s.set_has_bg(false));
                }
            }
            // Kapaksız şarkı: önceki şarkının vurgusu ve zemini kalmasın.
            _ => self.clear_images(),
        }
        #[cfg(not(target_os = "android"))]
        self.request_mini_cover();
    }

    /// Mini oynatıcı açıksa ve küçük kapak ona yetmiyorsa çalan şarkının büyük kapağını ister.
    #[cfg(not(target_os = "android"))]
    pub fn request_mini_cover(&self) {
        if let (Some(loader), Some(t)) = (&self.images, &self.track)
            && crate::mini_player::cover_px().is_some_and(|px| px > crate::images::COVER_PX)
            && let Some(cover) = t.best_thumbnail(crate::images::MINI_COVER_PX)
        {
            loader.request(&self.key, &cover.url, ImageKind::Mini);
        }
    }

    fn clear_images(&mut self) {
        self.bg_has_image = false;
        self.bg_pending = None;
        self.bg_expected = false;
        self.cover_pending = None;
        self.accent_pending = None;
        let ui = self.ui.upgrade();
        if let Some(ui) = ui {
            let s = ui.global::<AppState>();
            ui.global::<crate::Sinema>().set_bekliyor(false);
            s.set_has_cover(false);
            s.set_has_bg(false);
        }
        self.set_cover_accent(DEFAULT_ACCENT);
    }

    /// Görsel iş parçacığından gelen sonuç; eski şarkıya aitse atılır.
    pub fn on_image(&mut self, res: ImageResult) {
        if res.key != self.key {
            return;
        }
        #[cfg(not(target_os = "android"))]
        if matches!(res.kind, ImageKind::Cover | ImageKind::Mini) {
            crate::mini_player::on_cover(&res.key, res.buffer.as_ref());
        }
        if res.kind == ImageKind::Mini {
            return;
        }
        if let ImageKind::Background(px) = res.kind
            && self.prefs.background_px != Some(px)
            && px != FULLSCREEN_BG_PX
        {
            return;
        }
        let Some(ui) = self.ui.upgrade() else { return };
        let s = ui.global::<AppState>();
        let Some(buf) = res.buffer else {
            // Alınamadı: önceki şarkının vurgusu/zemini yerine varsayılanlar.
            match res.kind {
                ImageKind::Cover => {
                    ui.global::<crate::Sinema>().set_bekliyor(false);
                    self.offer_accent(&res.key, DEFAULT_ACCENT);
                }
                ImageKind::Background(px) if self.prefs.background_px == Some(px) => {
                    self.bg_has_image = false;
                    s.set_has_bg(false);
                    self.release_accent();
                }
                // Yalnız tam ekran sözler için istenen zemin: kapak zemini etkilenmez.
                ImageKind::Background(_) | ImageKind::Mini => {}
            }
            return;
        };
        let img = Image::from_rgba8(buf);
        match res.kind {
            ImageKind::Cover => self.show_cover(res.key, img, res.accent),
            // Yukarıda mini oynatıcıya verildi.
            ImageKind::Mini => {}
            ImageKind::Background(px) => {
                // Tam ekran sözlerin zemini kapak zemini kapalıyken de istenir.
                ui.global::<NowState>()
                    .set_fullscreen_background(img.clone());
                if self.prefs.background_px == Some(px) {
                    self.show_background(res.key, img);
                }
            }
        }
    }

    /// Kapak katmanını çevirir (player_bar.slint iki katman). Önceki geçiş sürerken gelen kapak o
    /// geçiş bitince uygulanır; arada yalnız en son kapak tutulur. Vurgu kapakla aynı anda verilir.
    fn show_cover(&mut self, key: String, img: Image, accent: (u8, u8, u8)) {
        if self.quiet {
            // Oyun modu: görsel uygulanmaz, yalnız en son kapak tutulur (çıkışta `flush_pending`).
            self.cover_pending = Some((key, img, accent));
            if let Some(ui) = self.ui.upgrade() {
                ui.global::<crate::Sinema>().set_bekliyor(false);
            }
            return;
        }
        let fade = self.ui.upgrade().map_or(Duration::ZERO, |ui| {
            Duration::from_millis(ui.global::<crate::Animations>().get_song_ms().max(0) as u64)
        });
        if let Some(at) = self.cover_flip_at {
            let elapsed = at.elapsed();
            if elapsed < fade {
                self.cover_pending = Some((key, img, accent));
                if !self.minimized && !self.quiet {
                    self.cover_timer.start(
                        slint::TimerMode::SingleShot,
                        fade.saturating_sub(elapsed),
                        || {
                            with_shell(|sh| {
                                if let Some((key, img, accent)) = sh.cover_pending.take()
                                    && key == sh.key
                                {
                                    sh.show_cover(key, img, accent);
                                }
                            })
                        },
                    );
                }
                return;
            }
        }
        self.state(|s| {
            s.set_cover(img);
            s.set_has_cover(true);
        });
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<crate::Sinema>().set_bekliyor(false);
        }
        self.cover_flip_at = Some(Instant::now());
        self.offer_accent(&key, accent);
    }

    /// Boştaki katmana yazıp çevirir (`Motion.slow` çapraz geçiş). Bir geçiş sürerken gelen görüntü
    /// o geçiş bitince uygulanır; arada yalnız en son görüntü tutulur. Böylece yarı görünür bir
    /// katmanın içeriği hiç birden değişmez.
    fn show_background(&mut self, key: String, img: Image) {
        if self.quiet {
            // Oyun modu: zemin uygulanmaz, yalnız en sonuncusu tutulur (çıkışta `flush_pending`).
            self.bg_pending = Some((key, img));
            return;
        }
        let fade =
            self.ui.upgrade().map_or(Duration::ZERO, |ui| {
                Duration::from_millis(
                    ui.global::<crate::Animations>().get_background_ms().max(0) as u64
                )
            });
        if let Some(at) = self.bg_flip_at {
            let elapsed = at.elapsed();
            if elapsed < fade {
                self.bg_pending = Some((key, img));
                // Küçültülmüşken zamanlayıcı kurulmaz: pencere geri gelince uygulanır.
                if !self.minimized && !self.quiet {
                    self.bg_timer.start(
                        slint::TimerMode::SingleShot,
                        fade.saturating_sub(elapsed),
                        || {
                            with_shell(|sh| {
                                // Bekleyen zemin başka bir şarkıya aitse atılır.
                                if let Some((key, img)) = sh.bg_pending.take()
                                    && key == sh.key
                                {
                                    sh.show_background(key, img);
                                }
                            })
                        },
                    );
                }
                return;
            }
        }
        let Some(ui) = self.ui.upgrade() else { return };
        let s = ui.global::<AppState>();
        if !self.bg_has_image {
            // İlk görüntü: katman grubu zaten `Motion.slow` içinde beliriyor.
            s.set_bg_a(img);
            s.set_bg_show_b(false);
        } else if s.get_bg_show_b() {
            s.set_bg_a(img);
            s.set_bg_show_b(false);
        } else {
            s.set_bg_b(img);
            s.set_bg_show_b(true);
        }
        self.bg_has_image = true;
        self.bg_flip_at = Some(Instant::now());
        s.set_has_bg(true);
        // Zemin ve ortam tonu aynı şarkıdan, aynı anda.
        self.release_accent();
    }

    fn on_sleep(&mut self, rem: Option<u64>) {
        let view = sleep_view(rem, self.sleep_eot, self.sleep_running);
        // Duraklatılmış/arabelleğe alan sayaç sabit durur: arayüz kendi başına azaltmaz.
        self.sleep_deadline = rem
            .filter(|_| view.ticking)
            .map(|ms| Instant::now() + Duration::from_millis(ms));
        self.state(|s| {
            s.set_sleep_active(rem.is_some());
            s.set_sleep_end_of_track(view.end_of_track);
            s.set_sleep_text(view.text.as_str().into());
        });
        if view.ticking {
            self.sleep_timer
                .start(slint::TimerMode::Repeated, Duration::from_secs(15), || {
                    with_shell(|sh| sh.tick_sleep())
                });
        } else {
            self.sleep_timer.stop();
        }
    }

    fn tick_sleep(&mut self) {
        let Some(deadline) = self.sleep_deadline else {
            self.sleep_timer.stop();
            return;
        };
        let left = deadline
            .saturating_duration_since(Instant::now())
            .as_millis() as u64;
        self.state(|s| s.set_sleep_text(sleep_label(Some(left)).into()));
    }
}

/// Kenar çubuğu satırı (iş parçacıkları arasında taşınabilir; görüntü UI'da yüklenir).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SidebarEntry {
    pub kind: String,
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub art_url: String,
    pub pinned: bool,
    pub menu_id: String,
    /// 0 beğenilenler ve sabitlenenler, 1 altındaki tek karışık liste (aralarında ayırıcı yok).
    pub section: i32,
    /// Otomatik sanatçı (son ve sık dinlenen): "Kitaplıktan kaldır" yalnız burada.
    pub auto: bool,
    /// Şarkı sayısı; 0 bilinmiyor.
    pub count: i32,
    /// Klasör kimliği (0: yok) ve adı.
    pub folder: i32,
    pub folder_name: String,
    /// Bu cihaza inmiş şarkısı var.
    pub downloaded: bool,
    /// Buradan çalınıp dinlendi sayılan şarkılar ve son çalınma sırası (büyük olan yeni, 0: hiç);
    /// ikisi de listeler son sıralandığı andaki hali.
    pub plays: i32,
    pub seen: i32,
    /// Son çalınma sırası, şimdiki hali ("Son çalınanlar" için).
    pub recent: i32,
}

impl From<SidebarEntry> for SidebarItem {
    fn from(e: SidebarEntry) -> Self {
        SidebarItem {
            kind: e.kind.into(),
            id: e.id.into(),
            title: crate::pages::ui_text(&e.title),
            subtitle: crate::pages::ui_text(&e.subtitle),
            art: slint::Image::default(),
            art_url: e.art_url.into(),
            pinned: e.pinned,
            menu_id: e.menu_id.into(),
            section: e.section,
            auto: e.auto,
            count: e.count,
            folder: e.folder,
            folder_name: e.folder_name.into(),
            downloaded: e.downloaded,
            plays: e.plays,
            seen: e.seen,
            recent: e.recent,
        }
    }
}

/// Satırlara dinlenme sayısını ve son çalınma sıralarını yazar: `stats` sıralamanın kullandığı
/// hal, `played` şimdiki.
fn rank_rows(
    rows: &mut [SidebarEntry],
    stats: &flowy_store::SourceStats,
    played: &[flowy_store::PlayedSource],
) {
    let rank = |mut times: Vec<i64>| {
        times.sort_unstable();
        times.dedup();
        move |at: i64| {
            times
                .binary_search(&at)
                .map_or(0, |i| i32::try_from(i + 1).unwrap_or(i32::MAX))
        }
    };
    let seen = rank(stats.values().map(|s| s.1).collect());
    let recent = rank(played.iter().map(|p| p.played_at).collect());
    for e in rows {
        let key = match e.kind.as_str() {
            "playlist" => ("local", e.menu_id.as_str()),
            "rplaylist" => ("playlist", e.id.as_str()),
            kind => (kind, e.id.as_str()),
        };
        if let Some(&(plays, at)) = stats.get(&(key.0.to_string(), key.1.to_string())) {
            e.plays = i32::try_from(plays).unwrap_or(i32::MAX);
            e.seen = seen(at);
        }
        e.recent = played
            .iter()
            .find(|p| (p.kind.as_str(), p.key.as_str()) == key)
            .map_or(0, |p| recent(p.played_at));
    }
}

/// Kenar çubuğu küçük resmi: verilen adres (kart boyutunda önbellekte) tek parçalık mozaik
/// olarak 96 px'e küçültülür; boşsa boş.
fn side_art(card_url: &str) -> String {
    if card_url.is_empty() {
        return String::new();
    }
    crate::images::mosaic_key(crate::pages::card_art_px(), &[card_url.to_string()])
}

/// Kenar çubuğu verisini `Store`'dan okur (UI iş parçacığı dışında çağrılır).
pub fn load_sidebar(store: &flowy_store::Store) -> (Vec<SidebarEntry>, Vec<SidebarEntry>) {
    let (pinned, lists, _) = load_sidebar_with_folders(store);
    (pinned, lists)
}

/// Klasörler, içinde sabitlenmemiş bir liste olmasa da rafta yer alır.
pub fn load_sidebar_with_folders(
    store: &flowy_store::Store,
) -> (
    Vec<SidebarEntry>,
    Vec<SidebarEntry>,
    Vec<flowy_store::Folder>,
) {
    use crate::pages::library::{PIN_META_SCOPE, PinMeta, pin_meta_key};
    use flowy_store::PinKind;
    // Yerel listelerin eski göreli sırası (oynatılmamışlar bu sırayla kalır).
    let playlists = store.sidebar_playlists().unwrap_or_else(|e| {
        crate::warn(format!("çalma listeleri okunamadı: {e:#}"));
        Vec::new()
    });
    // Liste kapakları: ilk şarkıların farklı albüm kapaklarından mozaik (satır boyutu parçalar).
    let covers: std::collections::HashMap<i64, String> = playlists
        .iter()
        .map(|p| {
            let head = store
                .playlist_head(p.id, crate::pages::MOSAIC_SCAN)
                .unwrap_or_default();
            (
                p.id,
                crate::pages::mosaic_art_url(&head, crate::pages::ROW_ART_PX),
            )
        })
        .collect();
    // Klasördeki listelerin altyazısında klasör yolu ("Üst › Alt") görünür.
    let folders = store.folders().unwrap_or_default();
    let item = |p: &flowy_store::LocalPlaylist| {
        let path = p
            .folder
            .and_then(|f| crate::pages::library::folder_title(&folders, f));
        SidebarEntry {
            folder: p.folder.and_then(|f| i32::try_from(f).ok()).unwrap_or(0),
            folder_name: p
                .folder
                .and_then(|f| folders.iter().find(|x| x.id == f))
                .map(|f| f.name.clone())
                .unwrap_or_default(),
            ..playlist_item(
                p,
                covers.get(&p.id).map_or("", String::as_str),
                path.as_deref(),
            )
        }
    };
    // Eski sürümlerde Beğenilenler sabitlenebilirdi: o kayıt yerini ve sabitleme hakkını
    // boşuna tutmasın (Beğenilenler her zaman en üsttedir).
    let _ = store.set_pinned(PinKind::Liked, "", false);
    // "Bu sanatçıyı çalma": engelli sanatçı sabitli olsa da kenar çubuğunda görünmez.
    let blocked = crate::pages::sidebar_artists::hidden_set(store);
    // Beğenilen şarkılar kitaplığın hep ilk satırıdır; sabitlenmez, kaldırılamaz, sıralanamaz.
    let liked_count = crate::pages::library::liked_count_ui(store);
    let liked = SidebarEntry {
        kind: "liked".into(),
        id: crate::pages::LIKED_ROUTE.into(),
        title: t("Beğenilen şarkılar").into(),
        // Android'da birleşik sayı, yalnız anahtarlarla (şarkılar kurulmaz); başka yerde yerel.
        subtitle: liked_subtitle(liked_count),
        count: liked_count.map_or(0, |n| i32::try_from(n).unwrap_or(i32::MAX)),
        pinned: true,
        ..Default::default()
    };
    let smart: Vec<crate::pages::SmartEntry> = if store
        .get(crate::keys::SHOW_SMART_PLAYLISTS)
        .unwrap_or(false)
    {
        crate::pages::smart_entries(store, crate::pages::ROW_ART_PX)
    } else {
        Vec::new()
    };
    let mut pinned: Vec<SidebarEntry> = std::iter::once(liked)
        .chain(smart.into_iter().map(|entry| SidebarEntry {
            kind: "smart".into(),
            id: entry.playlist.route_id().into(),
            title: entry.playlist.display_title().into(),
            subtitle: t("Akıllı liste").into(),
            art_url: entry.cover,
            section: 0,
            ..Default::default()
        }))
        .chain(
            store
                .pinned()
                .unwrap_or_else(|e| {
                    crate::warn(format!("sabitlenenler okunamadı: {e:#}"));
                    Vec::new()
                })
                .into_iter()
                .filter_map(|(kind, key)| match kind {
                    PinKind::Liked => None,
                    PinKind::Automatic => {
                        if !store.get(flowy_core::LISTS_ENABLED_KEY).unwrap_or(true)
                            || !store.stats_enabled()
                        {
                            return None;
                        }
                        let route = crate::pages::automatic::Route::parse(&key)?;
                        let meta = store
                            .cache_get_scoped(PIN_META_SCOPE, &pin_meta_key(kind, &key))
                            .and_then(|j| serde_json::from_str::<PinMeta>(&j).ok());
                        Some(SidebarEntry {
                            kind: "automatic".into(),
                            art_url: meta.as_ref().map(|m| m.art_url.clone()).unwrap_or_default(),
                            title: meta.map(|m| m.title).unwrap_or_else(|| {
                                crate::pages::automatic::title(route.id, "").to_string()
                            }),
                            subtitle: t("Otomatik liste").into(),
                            id: key.clone(),
                            menu_id: key,
                            pinned: true,
                            ..Default::default()
                        })
                    }
                    PinKind::Playlist => {
                        playlists.iter().find(|p| p.id.to_string() == key).map(item)
                    }
                    // Ad, sabitlerken önbelleğe yazılan bilgiden gelir.
                    PinKind::Album | PinKind::Artist => {
                        let meta: Option<PinMeta> = store
                            .cache_get_scoped(PIN_META_SCOPE, &pin_meta_key(kind, &key))
                            .and_then(|j| serde_json::from_str(&j).ok());
                        let album = kind == PinKind::Album;
                        if !album
                            && crate::pages::sidebar_artists::is_hidden(
                                &blocked,
                                &key,
                                meta.as_ref().map_or("", |m| m.title.as_str()),
                            )
                        {
                            return None;
                        }
                        let art = meta
                            .as_ref()
                            .map(|m| {
                                if album {
                                    side_art(&m.art_url)
                                } else {
                                    crate::images::photo_key(&m.art_url)
                                }
                            })
                            .unwrap_or_default();
                        let subtitle = match (&meta, album) {
                            (Some(m), true) if !m.subtitle.trim().is_empty() => {
                                tf("Albüm • {artist}", &[("artist", &m.subtitle.trim())])
                            }
                            (_, true) => t("Albüm").to_string(),
                            (_, false) => t("Sanatçı").to_string(),
                        };
                        Some(SidebarEntry {
                            kind: if album { "album" } else { "artist" }.into(),
                            title: meta.map(|m| m.title).unwrap_or_else(|| key.clone()),
                            subtitle,
                            art_url: art,
                            pinned: true,
                            menu_id: key.clone(),
                            id: key,
                            ..Default::default()
                        })
                    }
                }),
        )
        .collect();
    for e in &mut pinned {
        e.section = 0;
    }
    // Sabitlenenlerin altında tek karışık liste: sabitlenmemiş yerel listeler, takip edilen,
    // otomatik ve çalınmış sanatçılar, çalınmış albüm ve uzak listeler. Sıra
    // `pages::library::most_played`; hiç oynatılmayanlar eski göreli sıralarıyla
    // (sanatçılar, sonra listeler) en sonda.
    let pinned_artists: std::collections::HashSet<String> = pinned
        .iter()
        .filter(|e| e.kind == "artist")
        .map(|e| e.id.clone())
        .collect();
    let pinned_albums: std::collections::HashSet<String> = pinned
        .iter()
        .filter(|e| e.kind == "album")
        .map(|e| e.id.clone())
        .collect();
    let played = store.played_sources().unwrap_or_else(|e| {
        crate::warn(format!("çalınan kaynaklar okunamadı: {e:#}"));
        Vec::new()
    });
    // Sayılar listeler son sıralandığı andaki haliyle: liste bakılırken yer değiştirmesin.
    let stats = store.source_stats().unwrap_or_else(|e| {
        crate::warn(format!("dinlenme sayıları okunamadı: {e:#}"));
        Default::default()
    });
    let (mut mixed, remote) =
        followed_and_played(store, &pinned_artists, &pinned_albums, &played, &stats);
    // Yerel listeler sanatçılarla çalınanların arasında: oynatılmayanlar bu sırayla kalır.
    mixed.extend(playlists.iter().filter(|p| !p.pinned).map(item));
    mixed.extend(remote);
    for e in &mut mixed {
        if e.kind != "playlist" {
            e.art_url = match e.kind.as_str() {
                "artist" => crate::images::photo_key(&e.art_url),
                _ => side_art(&e.art_url),
            };
        }
    }
    rank_rows(&mut mixed, &stats, &played);
    let mut lists = crate::pages::library::most_played(mixed, |e| {
        (u32::try_from(e.plays).unwrap_or(0), i64::from(e.seen))
    });
    if let Some(inmis) = SidebarDownloads::load(store) {
        for e in pinned.iter_mut().chain(&mut lists) {
            e.downloaded = inmis.contains(&e.kind, &e.id);
        }
    }
    (pinned, lists, folders)
}

/// Kenar çubuğunun ve "En çok dinlenenler" kitaplık sayfasının ortak adayları: takip edilen ve
/// otomatik sanatçılar ile çalınmış albüm, uzak liste ve sanatçılar (sabitlenenler hariç).
/// Kapak adresleri ham gelir; yerel listeleri çağıran ekler.
pub(crate) fn followed_and_played(
    store: &flowy_store::Store,
    pinned_artists: &std::collections::HashSet<String>,
    pinned_albums: &std::collections::HashSet<String>,
    played: &[flowy_store::PlayedSource],
    stats: &flowy_store::SourceStats,
) -> (Vec<SidebarEntry>, Vec<SidebarEntry>) {
    let blocked = crate::pages::sidebar_artists::hidden_set(store);
    let (followed, auto) = crate::pages::sidebar_artists::sidebar_artists(store, pinned_artists);
    let artist_row = |id: String, name: String, art: String, auto: bool| SidebarEntry {
        kind: "artist".into(),
        title: name,
        subtitle: t("Sanatçı").to_string(),
        art_url: art,
        menu_id: id.clone(),
        id,
        section: 1,
        auto,
        ..Default::default()
    };
    let artists: Vec<SidebarEntry> = followed
        .into_iter()
        .map(|f| artist_row(f.id, f.name, f.art_url, false))
        .chain(
            auto.into_iter()
                .map(|a| artist_row(a.id, a.name, a.art_url, true)),
        )
        .collect();
    // Çalınmış albüm ve uzak çalma listeleri: ad ve kapak oynatırken kaydedilir, ağ gerekmez.
    // Profilinden çalınmış ama takip edilmeyen sanatçı da adıyla ve kapağıyla girer; "Kitaplıktan
    // kaldır" ile gizlenen geri gelmez, ayar kapalıysa hiçbiri girmez.
    let shown: std::collections::HashSet<&str> = artists.iter().map(|e| e.id.as_str()).collect();
    let artists_on = crate::pages::sidebar_artists::auto_enabled(store);
    let removed = crate::pages::sidebar_artists::prefs(store).removed;
    let mut candidates: Vec<&flowy_store::PlayedSource> = played
        .iter()
        .filter(|p| !p.title.is_empty())
        .filter(|p| match p.kind.as_str() {
            "album" => !pinned_albums.contains(&p.key),
            "playlist" => true,
            "artist" => {
                artists_on
                    && !shown.contains(p.key.as_str())
                    && !pinned_artists.contains(&p.key)
                    && !removed.contains(&p.key)
                    && !crate::pages::sidebar_artists::is_hidden(&blocked, &p.key, &p.title)
            }
            _ => false,
        })
        .collect();
    let stat = |p: &flowy_store::PlayedSource| stats.get(&(p.kind.clone(), p.key.clone()));
    // Aday kümesi de sıra gibi dondurulmuştur: sınır, görüntüdeki zamanlarla hesaplanır. Görüntüden
    // sonra ilk kez çalınanlar sona eklenir, kimseyi dışarı itmez.
    candidates.sort_by_key(|p| std::cmp::Reverse(stat(p).map(|s| s.1)));
    let known = candidates.iter().filter(|p| stat(p).is_some()).count();
    // Sınır en yenileri tutar; en çok dinlenenler sınırın gerisinde kalsa da girer.
    let mut top: Vec<_> = candidates
        .iter()
        .filter_map(|p| {
            let stat = *stat(p)?;
            (stat.0 > 0).then_some((stat, (p.kind.as_str(), p.key.as_str())))
        })
        .collect();
    top.sort_by_key(|(stat, _)| std::cmp::Reverse(*stat));
    top.truncate(crate::pages::library::TOP_PLAYED);
    let mut remote = Vec::new();
    for (_, p) in candidates.iter().enumerate().filter(|(i, p)| {
        *i < PLAYED_REMOTE_MAX.min(known)
            || (*i >= known && *i < known + PLAYED_REMOTE_MAX)
            || top
                .iter()
                .any(|(_, k)| *k == (p.kind.as_str(), p.key.as_str()))
    }) {
        if p.kind == "artist" {
            remote.push(artist_row(
                p.key.clone(),
                p.title.clone(),
                p.art_url.clone(),
                true,
            ));
            continue;
        }
        let album = p.kind == "album";
        let subtitle = match (album, p.subtitle.trim()) {
            (true, artist) if !artist.is_empty() => tf("Albüm • {artist}", &[("artist", &artist)]),
            (true, _) => t("Albüm").to_string(),
            (false, _) => t("Çalma listesi").to_string(),
        };
        remote.push(SidebarEntry {
            // "rplaylist": uzak çalma listesi (yerel liste "playlist").
            kind: if album { "album" } else { "rplaylist" }.into(),
            id: p.key.clone(),
            title: p.title.clone(),
            subtitle,
            art_url: p.art_url.clone(),
            menu_id: p.key.clone(),
            section: 1,
            ..Default::default()
        });
    }
    (artists, remote)
}

/// İlk yükleme ve indirme olayları aynı koleksiyon kimliklerini kullanır.
pub(crate) struct SidebarDownloads(
    std::collections::HashSet<(flowy_store::CollectionKind, String)>,
);

impl SidebarDownloads {
    pub(crate) fn load(store: &flowy_store::Store) -> Option<Self> {
        let colls = store
            .download_collections()
            .map_err(|e| {
                crate::warn(format!("indirilen listeler okunamadı: {e:#}"));
            })
            .ok()?;
        Some(Self(
            colls
                .into_iter()
                .filter(|c| c.done_count > 0)
                .map(|c| (c.kind, c.id))
                .collect(),
        ))
    }

    fn contains(&self, kind: &str, id: &str) -> bool {
        use flowy_store::CollectionKind as K;
        match kind {
            "liked" => self.0.iter().any(|(k, _)| *k == K::Liked),
            "album" => self.0.contains(&(K::Album, id.to_owned())),
            "playlist" | "rplaylist" => self.0.contains(&(K::Playlist, id.to_owned())),
            "automatic" => self.0.contains(&(K::Automatic, id.to_owned())),
            _ => false,
        }
    }

    pub(crate) fn update(&self, model: &ModelRc<SidebarItem>) -> bool {
        let mut changed = false;
        for i in 0..model.row_count() {
            let Some(mut row) = model.row_data(i) else {
                continue;
            };
            let downloaded = self.contains(&row.kind, &row.id);
            if row.downloaded != downloaded {
                row.downloaded = downloaded;
                model.set_row_data(i, row);
                changed = true;
            }
        }
        changed
    }
}

#[test]
fn sidebar_downloads_update_existing_rows_after_completion_removal_and_clear() {
    use flowy_store::CollectionKind as K;
    let model = ModelRc::new(VecModel::from(
        ["playlist", "album", "rplaylist", "liked", "artist"]
            .into_iter()
            .map(|kind| SidebarItem {
                kind: kind.into(),
                id: "aynı".into(),
                ..Default::default()
            })
            .collect::<Vec<_>>(),
    ));
    let states = || model.iter().map(|row| row.downloaded).collect::<Vec<_>>();
    let done = SidebarDownloads(
        [
            (K::Playlist, "aynı".into()),
            (K::Album, "aynı".into()),
            (K::Liked, "liked".into()),
        ]
        .into(),
    );
    assert!(done.update(&model));
    assert_eq!(states(), [true, true, true, true, false]);
    assert!(!done.update(&model));
    let remaining = SidebarDownloads([(K::Album, "aynı".into())].into());
    assert!(remaining.update(&model));
    assert_eq!(states(), [false, true, false, false, false]);
    assert!(SidebarDownloads(Default::default()).update(&model));
    assert_eq!(states(), [false; 5]);
}

/// Kenar çubuğuna giren çalınmış albüm ve uzak liste sayısı üst sınırı.
const PLAYED_REMOTE_MAX: usize = 30;

/// "Çalma listesi • 12 şarkı" (sayı bilinmiyorsa yalnız tür).
pub fn liked_subtitle(count: Option<usize>) -> String {
    match count {
        Some(n) => tn("Çalma listesi • {n} şarkı", n),
        None => t("Çalma listesi").into(),
    }
}

fn playlist_item(
    p: &flowy_store::LocalPlaylist,
    cover: &str,
    folder_path: Option<&str>,
) -> SidebarEntry {
    SidebarEntry {
        kind: "playlist".into(),
        id: crate::pages::controller::local_route(p.id),
        title: p.name.clone(),
        subtitle: match folder_path {
            Some(path) => format!("{path} • {}", tn("{n} şarkı", p.track_count as usize)),
            None => tn("Çalma listesi • {n} şarkı", p.track_count as usize),
        },
        art_url: cover.into(),
        pinned: p.pinned,
        menu_id: p.id.to_string(),
        section: 1,
        count: i32::try_from(p.track_count).unwrap_or(i32::MAX),
        ..Default::default()
    }
}

#[cfg(test)]
mod saved_queue_source_marks {
    use super::SavedQueue;

    #[test]
    fn an_old_record_has_no_marks_and_a_new_one_keeps_them_in_step() {
        let old = r#"{"tracks":[],"source":"single","position_ms":0}"#;
        let old: SavedQueue = serde_json::from_str(old).expect("eski kayıt");
        assert!(old.from_source.is_empty());
        let track = |id: &str| flowy_plugin_api::Track {
            id: id.into(),
            provider: "fake".into(),
            title: String::new(),
            artists: Vec::new(),
            album: None,
            duration_ms: None,
            thumbnails: Vec::new(),
            explicit: false,
            view_count: None,
        };
        let mut q = SavedQueue {
            tracks: vec![track("a"), track(&"x".repeat(300)), track("c")],
            source: "single".into(),
            position_ms: 0,
            from_source: vec![true, false, true],
        };
        let json = serde_json::to_string(&q).unwrap();
        assert_eq!(serde_json::from_str::<SavedQueue>(&json).unwrap(), q);
        // Atılan şarkının işareti de atılır.
        q = q.sanitized();
        assert_eq!(q.from_source, [true, true]);
        q.from_source.pop();
        assert!(q.sanitized().from_source.is_empty());
    }
}
