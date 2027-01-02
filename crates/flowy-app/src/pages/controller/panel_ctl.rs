//! Sağdaki "Şimdi çalan" paneli (bağlam başlığı, sanatçı kartı, Benzer listesi, paylaş) ve
//! konum çubuğunun dalga biçimi. Panel kapalıyken ağ isteği yapılmaz; açılınca çalan şarkı için
//! tembel yüklenir ve sonuçlar önbelleğe alınır.

use std::collections::{HashMap, VecDeque};

use flowy_core::{AppCommand, CoreEvent, NowPlaying, QueueSource, track_key};
use flowy_plugin_api::{Artist, MetadataProvider, ProviderResult, Track, best_thumbnail};
use flowy_store::PinKind;
use slint::{ComponentHandle, Image, Model, SharedString};

use super::{
    PIN_META_SCOPE, PagesCtl, PinMeta, pin_error_text, pin_meta_key, post_pages, toast, vec_model,
    with_pages,
};
use crate::i18n::t;
use crate::meta::guarded;
use crate::pages::now_panel::{about_line, about_target, context_name, context_title, wave_bars};
use crate::pages::{card_art_px, panel_art_px, panel_art_url, sized_thumb};
use crate::{AppState, NowState, RelatedItem, SettingsState, keys, warn};

/// Bellekte tutulan sanatçı kartı ve benzer listesi sayısı.
const CACHE_ENTRIES: usize = 24;
/// Benzer listesinde gösterilen en çok şarkı.
const RELATED_MAX: usize = 8;

#[derive(Clone)]
struct About {
    name: String,
    art_url: String,
    line: String,
}

#[derive(Default)]
pub(super) struct PanelState {
    /// Panel şu an açık mı (Slint `AppState.panel-open` yansıması).
    open: bool,
    /// Açık sekme: 1 sanatçı, 2 benzer, 3 ikisi birlikte (Flowtube).
    tab: i32,
    wanted: (bool, bool),
    about_gen: u64,
    about_cache: HashMap<String, About>,
    about_order: VecDeque<String>,
    /// Sanatçı kartının kapak adresi (küçük resim gelince eşleşir).
    pub(super) about_art_url: String,
    related_gen: u64,
    related_cache: HashMap<String, Vec<Track>>,
    related_order: VecDeque<String>,
    related_tracks: Vec<Track>,
    /// Dalga biçimi istenen şarkı anahtarı (geç gelen sonuçlar elenir).
    peaks_key: String,
    /// Söz kartının dalgasını beklediği şarkı (seçim ya da kart sayfası açıkken).
    card_track: Option<Track>,
}

impl PanelState {
    fn requests(&mut self, phone: bool, changed: bool) -> (bool, bool) {
        let both = self.open || phone;
        let wanted = (
            both || matches!(self.tab, 1 | 3),
            both || matches!(self.tab, 2 | 3),
        );
        let old = std::mem::replace(&mut self.wanted, wanted);
        (
            wanted.0 && (changed || !old.0),
            wanted.1 && (changed || !old.1),
        )
    }
}

#[test]
fn plakci_tabs_request_only_visible_data_on_open_and_track_change() {
    let mut panel = PanelState::default();
    assert_eq!(panel.requests(false, true), (false, false));
    panel.tab = 1;
    assert_eq!(panel.requests(false, false), (true, false));
    assert_eq!(panel.requests(false, true), (true, false));
    panel.tab = 2;
    assert_eq!(panel.requests(false, false), (false, true));
    assert_eq!(panel.requests(false, true), (false, true));
    panel.tab = 0;
    assert_eq!(panel.requests(false, true), (false, false));
    panel.tab = 3;
    assert_eq!(panel.requests(false, false), (true, true));
    assert_eq!(panel.requests(false, true), (true, true));
    panel.tab = 0;
    assert_eq!(panel.requests(false, false), (false, false));
    assert_eq!(panel.requests(true, false), (true, true));
    panel.open = true;
    assert_eq!(panel.requests(false, false), (false, false));
    assert_eq!(panel.requests(false, true), (true, true));
}

fn remember<V>(map: &mut HashMap<String, V>, order: &mut VecDeque<String>, key: String, v: V) {
    if map.insert(key.clone(), v).is_none() {
        order.push_back(key);
    }
    while order.len() > CACHE_ENTRIES {
        if let Some(old) = order.pop_front() {
            map.remove(&old);
        }
    }
}

impl PagesCtl {
    // --- Bağlam başlığı ---

    /// Her NowPlaying olayında: "<liste adı> çalınıyor".
    pub(super) fn panel_now_playing(&mut self, np: &NowPlaying) {
        let Some(ui) = self.ui() else { return };
        let library = ui.global::<AppState>().get_library();
        let name = context_name(np.source.as_ref(), np.track.as_ref(), |id| {
            (0..library.row_count())
                .filter_map(|i| library.row_data(i))
                .find(|r| r.id.as_str() == id)
                .map(|r| r.title.to_string())
        });
        let n = ui.global::<NowState>();
        let title = context_title(&name);
        if n.get_context_name().as_str() != name {
            n.set_context_name(name.into());
        }
        if n.get_context_title().as_str() != title {
            n.set_context_title(title.into());
        }
    }

    /// Şarkı değişti: panel verileri sıfırlanır, panel açıksa yenileri istenir; dalga biçimi istenir.
    pub(super) fn panel_track_changed(&mut self) {
        self.panel.related_tracks.clear();
        if let Some(ui) = self.ui() {
            let n = ui.global::<NowState>();
            n.set_related(vec_model(Vec::new()));
            n.set_related_loading(false);
        }
        self.panel.related_gen += 1;
        self.panel.about_gen += 1;
        if let Some(ui) = self.ui() {
            self.panel.open = ui.global::<AppState>().get_panel_open();
            let n = ui.global::<NowState>();
            n.set_about_id(SharedString::new());
            n.set_about_loading(false);
        }
        self.load_visible_panel_data(true);
        self.request_peaks();
    }

    fn load_visible_panel_data(&mut self, changed: bool) {
        let (about, related) = self.panel.requests(self.phone_now_open(), changed);
        if self.now_track.is_none() {
            return;
        }
        if about {
            self.load_about();
        }
        if related {
            self.load_exclusions();
            self.load_related();
        }
    }

    /// Panel açıldı ya da kapandı (Slint `changed`): kalıcı yazılır, açılınca tembel yüklenir.
    pub(super) fn panel_toggled(&mut self, open: bool) {
        if self.panel.open == open {
            return;
        }
        self.panel.open = open;
        self.persist(keys::NOW_PANEL_OPEN, open);
        self.load_visible_panel_data(false);
    }

    /// Telefon: tam ekran Şimdi çalıyor açıldı ya da kapandı (kalıcı ayara yazılmaz). Sanatçı ve
    /// benzer şarkılar yalnız açıkken yüklenir.
    pub(super) fn panel_phone_now(&mut self, _open: bool) {
        self.load_visible_panel_data(false);
    }

    pub(super) fn panel_width_committed(&mut self, w: f32) {
        let w = crate::pages::settings::clamp_panel_width(w.round().max(0.0) as u32);
        self.persist(keys::NOW_PANEL_WIDTH, w);
    }

    // --- Sanatçı hakkında ---

    fn load_about(&mut self) {
        let Some(ui) = self.ui() else { return };
        let n = ui.global::<NowState>();
        let Some((id, name)) = self.now_track.as_ref().and_then(about_target) else {
            n.set_about_id(SharedString::new());
            return;
        };
        self.panel.about_gen += 1;
        let gen_ = self.panel.about_gen;
        let same = n.get_about_id().as_str() == id;
        n.set_about_id(id.clone().into());
        n.set_about_can_follow(true);
        if !same {
            n.set_about_name(name.into());
            n.set_about_line(SharedString::new());
            n.set_about_art(Image::default());
            self.panel.about_art_url.clear();
        }
        // Takip durumu (sabitlenmiş sanatçı) depodan.
        let pin_id = id.clone();
        self.store(move |st| {
            let pinned = st
                .pinned()
                .unwrap_or_default()
                .iter()
                .any(|(k, key)| *k == PinKind::Artist && *key == pin_id);
            post_pages(move |p| {
                if let Some(ui) = p.ui()
                    && ui.global::<NowState>().get_about_id().as_str() == pin_id
                {
                    ui.global::<NowState>().set_about_following(pinned);
                }
            });
        });
        if let Some(a) = self.panel.about_cache.get(&id).cloned() {
            self.show_about(&id, &a);
            return;
        }
        let Some(meta) = self.meta.clone() else {
            return;
        };
        n.set_about_loading(true);
        let (yt, key) = (meta.yt.clone(), id.clone());
        meta.spawn(async move {
            let res = guarded(async move { yt.artist(&key).await }).await;
            post_pages(move |p| p.about_loaded(gen_, id, res));
        });
    }

    fn about_loaded(&mut self, gen_: u64, id: String, res: ProviderResult<Artist>) {
        let about = match res {
            Ok(a) => {
                let art_url = best_thumbnail(&a.summary.thumbnails, card_art_px())
                    .map(|t| sized_thumb(&t.url, card_art_px()))
                    .unwrap_or_default();
                let about = About {
                    name: a.summary.name.clone(),
                    art_url,
                    line: about_line(a.subscriber_count, a.albums.len()),
                };
                remember(
                    &mut self.panel.about_cache,
                    &mut self.panel.about_order,
                    id.clone(),
                    about.clone(),
                );
                about
            }
            Err(e) => {
                warn(format!("sanatçı kartı alınamadı: {e}"));
                if gen_ == self.panel.about_gen
                    && let Some(ui) = self.ui()
                {
                    ui.global::<NowState>().set_about_loading(false);
                }
                return;
            }
        };
        if gen_ == self.panel.about_gen {
            self.show_about(&id, &about);
        }
    }

    fn show_about(&mut self, id: &str, a: &About) {
        let Some(ui) = self.ui() else { return };
        let n = ui.global::<NowState>();
        if n.get_about_id().as_str() != id {
            return;
        }
        n.set_about_loading(false);
        n.set_about_name(a.name.clone().into());
        n.set_about_line(a.line.clone().into());
        if self.panel.about_art_url != a.art_url {
            self.panel.about_art_url = a.art_url.clone();
            n.set_about_art(Image::default());
        }
        if !a.art_url.is_empty() {
            self.want_art(a.art_url.clone().into(), card_art_px() as i32, true);
        }
    }

    /// Küçük resim geldi: sanatçı kartı ve Benzer satırları. Aynı adres sırada satır boyutunda
    /// da istenir; o küçük (ve hafif modda köşeleri işlenmiş) sonuç buraya yazılmaz.
    pub(super) fn apply_panel_art(&self, ui: &crate::AppWindow, url: &str, px: u32, img: &Image) {
        let n = ui.global::<NowState>();
        if px == card_art_px()
            && !self.panel.about_art_url.is_empty()
            && url == self.panel.about_art_url
        {
            n.set_about_art(img.clone());
        }
        if px != panel_art_px() {
            return;
        }
        super::fill(
            &n.get_related(),
            url,
            img,
            |r: &RelatedItem| &r.art_url,
            |r, i| r.art = i,
        );
    }

    /// "Takip et": sanatçıyı kenar çubuğuna sabitler (sanatçı sayfasındaki düğmeyle aynı kayıt).
    pub(super) fn toggle_about_follow(&mut self) {
        let Some(ui) = self.ui() else { return };
        let n = ui.global::<NowState>();
        let id = n.get_about_id().to_string();
        if id.is_empty() {
            return;
        }
        let want = !n.get_about_following();
        let meta = PinMeta {
            title: n.get_about_name().to_string(),
            subtitle: t("Sanatçı").to_string(),
            art_url: String::new(),
        };
        n.set_about_following(want);
        self.store(move |st| match st.set_pinned(PinKind::Artist, &id, want) {
            Ok(()) => {
                if want && let Ok(j) = serde_json::to_string(&meta) {
                    let _ = st.cache_put_scoped(
                        PIN_META_SCOPE,
                        &pin_meta_key(PinKind::Artist, &id),
                        &j,
                        3_153_600_000,
                    );
                }
                post_pages(|p| p.reload_library_and_sidebar());
                toast(if want {
                    t("Sabitlendi")
                } else {
                    t("Sabitleme kaldırıldı")
                });
            }
            Err(e) => {
                warn(format!("sabitlenemedi: {e:#}"));
                let back = !want;
                post_pages(move |p| {
                    if let Some(ui) = p.ui() {
                        ui.global::<NowState>().set_about_following(back);
                    }
                });
                toast(pin_error_text(st, want));
            }
        });
    }

    // --- Benzer ---

    fn load_related(&mut self) {
        let Some(track) = self.now_track.clone() else {
            return;
        };
        let Some(ui) = self.ui() else { return };
        let n = ui.global::<NowState>();
        let key = track_key(&track);
        self.panel.related_gen += 1;
        let gen_ = self.panel.related_gen;
        if let Some(list) = self.panel.related_cache.get(&key).cloned() {
            self.show_related(list);
            return;
        }
        // Yalnız YouTube video kimlikleri için radyo vardır (yerel dosyanın kimliği UUID'dir).
        if flowy_core::is_local(&track) || !flowy_core::is_video_id(&track.id) {
            n.set_related_loading(false);
            return;
        }
        let Some(meta) = self.meta.clone() else {
            return;
        };
        n.set_related_loading(true);
        let (yt, id) = (meta.yt.clone(), track.id.clone());
        meta.spawn(async move {
            let res = guarded(async move { yt.radio(&id).await }).await;
            post_pages(move |p| p.related_loaded(gen_, key, track.id, res));
        });
    }

    fn related_loaded(
        &mut self,
        gen_: u64,
        key: String,
        seed_id: String,
        res: ProviderResult<Vec<Track>>,
    ) {
        let list = match res {
            Ok(tracks) => {
                let mut seen = std::collections::HashSet::new();
                let list: Vec<Track> = tracks
                    .into_iter()
                    .filter(|t| t.id != seed_id && seen.insert(t.id.clone()))
                    .collect();
                remember(
                    &mut self.panel.related_cache,
                    &mut self.panel.related_order,
                    key,
                    list.clone(),
                );
                list
            }
            Err(e) => {
                warn(format!("benzer şarkılar alınamadı: {e}"));
                Vec::new()
            }
        };
        if gen_ == self.panel.related_gen {
            self.show_related(list);
        }
    }

    pub(super) fn refresh_related_filter(&mut self) {
        if self.panel.wanted.1
            && let Some(track) = self.now_track.as_ref()
            && let Some(list) = self.panel.related_cache.get(&track_key(track)).cloned()
        {
            self.show_related(list);
        }
    }

    fn show_related(&mut self, list: Vec<Track>) {
        let list: Vec<_> = list
            .into_iter()
            .filter(|track| self.recommendable(track))
            .take(RELATED_MAX)
            .collect();
        let Some(ui) = self.ui() else { return };
        let n = ui.global::<NowState>();
        n.set_related_loading(false);
        let items: Vec<RelatedItem> = list
            .iter()
            .map(|t| RelatedItem {
                title: crate::pages::ui_text(&t.title),
                artist: crate::pages::ui_text(&t.artist_line()),
                art: Image::default(),
                art_url: panel_art_url(t),
            })
            .collect();
        self.panel.related_tracks = list;
        n.set_related(vec_model(items));
        let urls: Vec<SharedString> = self
            .panel
            .related_tracks
            .iter()
            .map(panel_art_url)
            .collect();
        for url in urls {
            self.want_art(url, panel_art_px() as i32, false);
        }
    }

    /// Sıradaki listesinden bir şarkıya atla: önündeki sıradakiler kuyruktan düşer.
    pub(super) fn queue_play(&self, index: i32) {
        let Ok(n) = usize::try_from(index) else {
            return;
        };
        for _ in 0..n {
            self.send(AppCommand::RemoveUpcoming(0));
        }
        self.send(AppCommand::Next);
    }

    pub(super) fn play_related(&self, index: i32) {
        let Ok(i) = usize::try_from(index) else {
            return;
        };
        if i < self.panel.related_tracks.len() {
            self.send(AppCommand::PlayContext {
                tracks: self.panel.related_tracks.clone(),
                start: i,
                source: QueueSource::Radio,
            });
        }
    }

    // --- Paylaş ---

    pub(super) fn share_now(&self) {
        let url = self
            .now_track
            .as_ref()
            .and_then(|t| crate::pages::share::track_url(&t.id));
        use crate::pages::share::{Shared, share_link};
        // Android: `share_link` Kotlin'in arayüz iş parçacığını (en çok 3 sn) bekler; Slint
        // iş parçacığında değil, arka planda çalışır ve bildirim geri postalanır.
        #[cfg(target_os = "android")]
        {
            let Some(url) = url else {
                toast(t("Bağlantı kopyalanamadı"));
                return;
            };
            std::thread::spawn(move || match share_link(&url) {
                Shared::Copied => post_pages(|_| toast(t("Bağlantı kopyalandı"))),
                // Sistem paylaşım sayfası açıldı; ayrıca bildirim gerekmez.
                Shared::Sheet => {}
                Shared::Failed => post_pages(|_| toast(t("Bağlantı kopyalanamadı"))),
            });
        }
        #[cfg(not(target_os = "android"))]
        match url.map_or(Shared::Failed, |url| share_link(&url)) {
            Shared::Copied => toast(t("Bağlantı kopyalandı")),
            Shared::Sheet => {}
            Shared::Failed => toast(t("Bağlantı kopyalanamadı")),
        }
    }

    // --- Dalga biçimi ---

    /// Çalan şarkının dalga biçimini ister (önbellek dosyasından arka planda; ağdan indirmez).
    /// İki yerde çizilir: çalar çubuğunda (yalnız "Dalga biçimi" ayarı açıksa) ve masaüstü mini
    /// oynatıcısında (açıksa, ayardan bağımsız). İkisi de yoksa süren hesap iptal edilir. Pil
    /// dostu hazır ayarında ve oyun modunda hesaplanmaz.
    pub(super) fn request_peaks(&mut self) {
        // Runs on every song change: the system's battery saver is looked at again.
        self.refresh_beat_quiet();
        let Some(ui) = self.ui() else { return };
        ui.global::<NowState>()
            .set_wave_peaks(vec_model(Vec::new()));
        // Söz kartı bekliyorsa önce onun şarkısı hesaplanır (şarkı değişse de baştan başlamaz);
        // bitince ya da vazgeçilince çalan şarkıya dönülür.
        if let Some(t) = self.panel.card_track.clone() {
            let key = track_key(&t);
            if self.panel.peaks_key != key {
                self.panel.peaks_key = key;
                self.send_quiet(AppCommand::ComputePeaks(Some(t)));
            }
            return;
        }
        self.panel.peaks_key.clear();
        let shown = ui.global::<SettingsState>().get_waveform() || mini_open();
        let allowed = !self.chords_battery_saver() && !crate::game::ui_quiet();
        match &self.now_track {
            // Dalga biçimi önbellekteki YouTube sesinden çıkarılır; yerel dosyada gösterilmez.
            Some(t) if shown && allowed && !flowy_core::is_local(t) => {
                self.panel.peaks_key = track_key(t);
                self.send_quiet(AppCommand::ComputePeaks(Some(t.clone())));
            }
            _ => self.send_quiet(AppCommand::ComputePeaks(None)),
        }
        #[cfg(not(target_os = "android"))]
        if !allowed {
            self.read_mini_peaks();
        }
    }

    /// Hesap yapılmayan durumlarda (oyun modu, Pil dostu) mini oynatıcı açıksa daha önce
    /// kaydedilmiş dalga okunur (tek satırlık sorgu, ses çözülmez).
    #[cfg(not(target_os = "android"))]
    fn read_mini_peaks(&self) {
        let Some(t) = &self.now_track else { return };
        if !mini_open() || flowy_core::is_local(t) {
            return;
        }
        let (provider, id, key) = (t.provider.clone(), t.id.clone(), track_key(t));
        let _ = self.store_tx.send(Box::new(move |st: &flowy_store::Store| {
            if let Some(peaks) = st.peaks_get(&provider, &id, flowy_core::PEAKS_VERSION) {
                let _ = slint::invoke_from_event_loop(move || {
                    crate::mini_player::on_peaks(key, std::sync::Arc::new(peaks));
                });
            }
        }));
    }

    /// Çalan şarkının daha önce hesaplanmış dalgası (400 tepe) varsa `done`'a verir; yoksa hiç
    /// çağırmaz. Ses çözülmez, yalnız tek satır okunur.
    pub(crate) fn stored_peaks(&self, key: &str, done: impl FnOnce(Vec<u8>) + Send + 'static) {
        let Some(t) = self.now_track.as_ref().filter(|t| track_key(t) == key) else {
            return;
        };
        let (provider, id) = (t.provider.clone(), t.id.clone());
        let _ = self.store_tx.send(Box::new(move |st: &flowy_store::Store| {
            if let Some(peaks) = st.peaks_get(&provider, &id, flowy_core::PEAKS_VERSION) {
                let _ = slint::invoke_from_event_loop(move || done(peaks));
            }
        }));
    }

    /// Söz kartı `key` şarkısının dalgasını istiyor: kayıtlıysa hemen gelir, değilse bir kez
    /// hesaplanır ("Dalga biçimi" ayarından ve Pil dostu'dan bağımsız, telefonda da). Oyun
    /// modunda yalnız kayıtlı dalga okunur; yerel dosyada dalga yoktur. Şarkı tamamı inmeden
    /// çalıyorsa kalanı beklenmeden indirilir.
    pub(crate) fn card_wave_wanted(&mut self, key: &str) {
        let Some(t) = self.now_track.clone().filter(|t| track_key(t) == key) else {
            return;
        };
        if flowy_core::is_local(&t) {
            return;
        }
        if crate::game::ui_quiet() {
            let key = key.to_string();
            self.stored_peaks(&key.clone(), move |peaks| {
                post_pages(move |p| {
                    if let Some(ui) = p.ui() {
                        crate::lyric_card::on_peaks(&ui, &key, &peaks);
                    }
                })
            });
            return;
        }
        self.panel.card_track = Some(t);
        self.panel.peaks_key.clear();
        self.request_peaks();
        self.send_quiet(AppCommand::FinishPeaksFile(true));
    }

    /// Çalmayan bir şarkının kartı dalgasını istiyor: kayıtlıysa ya da sesi bu cihazdaysa gelir,
    /// kart için ses indirilmez. Oyun modunda hesaplanmaz.
    pub(super) fn card_wave_for(&mut self, track: flowy_plugin_api::Track) {
        if flowy_core::is_local(&track) || crate::game::ui_quiet() {
            return;
        }
        self.panel.card_track = Some(track);
        self.panel.peaks_key.clear();
        self.request_peaks();
    }

    /// Kart artık dalga beklemiyor (geldi, seçimden çıkıldı ya da sayfa kapandı): hesap yalnız
    /// kart içinse iptal edilir.
    pub(crate) fn card_wave_done(&mut self) {
        if self.panel.card_track.take().is_some() {
            self.send_quiet(AppCommand::FinishPeaksFile(false));
            self.sync_peaks();
        }
    }

    /// Mini oynatıcı açıldı ya da kapandı, oyun modu bitti: dalga gerekiyorsa istenir, artık
    /// gerekmiyorsa süren hesap bırakılır. Zaten istenmiş dalga yeniden istenmez.
    pub(super) fn sync_peaks(&mut self) {
        let kept = self.panel.peaks_key.as_str();
        let current = self.now_track.as_ref().map(track_key);
        let shown = mini_open()
            || self
                .ui()
                .is_some_and(|ui| ui.global::<SettingsState>().get_waveform());
        if !shown || current.as_deref() != Some(kept) {
            self.request_peaks();
        }
    }

    /// "Dalga biçimi" ayarı değişti.
    pub(super) fn waveform_changed(&mut self, _on: bool) {
        self.request_peaks();
    }

    /// Çekirdek olayı: dalga biçimi hazır.
    pub(super) fn panel_core_event(&mut self, ev: &CoreEvent) {
        let CoreEvent::Peaks { key, peaks } = ev else {
            return;
        };
        let Some(ui) = self.ui().filter(|_| *key == self.panel.peaks_key) else {
            return;
        };
        // Yalnız mini oynatıcı ya da kart için hesaplanan dalga çalar çubuğunda görünmez.
        if ui.global::<SettingsState>().get_waveform()
            && self
                .now_track
                .as_ref()
                .is_some_and(|t| track_key(t) == *key)
        {
            ui.global::<NowState>()
                .set_wave_peaks(vec_model(wave_bars(peaks)));
        }
        if self
            .panel
            .card_track
            .as_ref()
            .is_some_and(|t| track_key(t) == *key)
        {
            crate::lyric_card::on_peaks(&ui, key, peaks);
            super::cards_ctl::on_peaks(&ui, key, peaks);
            self.card_wave_done();
        }
    }
}

/// Masaüstü mini oynatıcısı ekranda mı (telefonda böyle bir pencere yoktur).
fn mini_open() -> bool {
    #[cfg(not(target_os = "android"))]
    {
        crate::mini_player::is_open()
    }
    #[cfg(target_os = "android")]
    {
        false
    }
}

/// Arayüz geri çağrıları.
pub(super) fn wire(ui: &crate::AppWindow) {
    let st = ui.global::<AppState>();
    st.on_toggle_panel(|| {
        with_pages(|p| {
            if let Some(ui) = p.ui() {
                let a = ui.global::<AppState>();
                a.set_panel_open(!a.get_panel_open());
            }
        });
    });
    st.on_queue_play(|i| with_pages(|p| p.queue_play(i)));
    st.on_panel_toggled(|open| with_pages(|p| p.panel_toggled(open)));
    ui.global::<crate::Plakci>().on_sekme_degisti(|tab| {
        with_pages(|p| {
            p.panel.tab = tab;
            p.load_visible_panel_data(false);
        })
    });
    st.on_panel_width_committed(|w| with_pages(|p| p.panel_width_committed(w)));
    st.on_queue_clear_manual(|| with_pages(|p| p.send(AppCommand::ClearManual)));
    st.on_sidebar_width_committed(|w| {
        with_pages(|p| {
            let w = crate::pages::settings::clamp_sidebar_width(w.round().max(0.0) as u32);
            if let Some(ui) = p.ui() {
                ui.global::<AppState>().set_sidebar_width(w as f32);
            }
            p.persist(crate::pages::settings::SIDEBAR_WIDTH, w);
        })
    });
    st.on_load_queue_recent(|| {
        with_pages(|p| {
            p.store(|st| {
                let tracks = st
                    .play_history(None, 100)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(_, t, _)| t)
                    .collect::<Vec<_>>();
                post_pages(move |p| {
                    let Some(ui) = p.ui() else { return };
                    let rows = tracks
                        .iter()
                        .enumerate()
                        .map(|(i, t)| {
                            crate::pages::track_row(
                                t,
                                i + 1,
                                p.is_hearted(&flowy_core::track_key(t)),
                            )
                        })
                        .collect();
                    p.lists.insert("queue-recent", tracks);
                    ui.global::<AppState>()
                        .set_queue_recent(super::vec_model(rows));
                });
            });
        })
    });

    let n = ui.global::<NowState>();
    n.on_toggle_about_follow(|| with_pages(|p| p.toggle_about_follow()));
    n.on_play_related(|i| with_pages(|p| p.play_related(i)));
    n.on_share_now(|| with_pages(|p| p.share_now()));
}

#[cfg(all(test, not(target_os = "android")))]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use super::*;
    use crate::mini_player::set_open_for_test;

    fn song(provider: &str, id: &str) -> Track {
        Track {
            provider: provider.into(),
            id: id.into(),
            title: id.into(),
            artists: vec![],
            album: None,
            duration_ms: Some(200_000),
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        }
    }

    /// Söz kartı dalgayı ayardan ve Pil dostu'dan bağımsız ister; vazgeçilince hesap bırakılır.
    #[test]
    fn the_lyric_card_asks_for_a_wave_once_and_lets_it_go() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = crate::AppWindow::new().unwrap();
        let (tx, _jobs) = crossbeam_channel::unbounded::<crate::StoreJob>();
        let mut p = PagesCtl::new(ui.as_weak(), tx, PathBuf::new(), 0);
        let asked = |p: &PagesCtl| p.panel.peaks_key.clone();
        let peaks = |key: &str| CoreEvent::Peaks {
            key: key.into(),
            peaks: Arc::new(vec![9; 400]),
        };
        let (a, b) = (song("yt", "a"), song("yt", "b"));
        assert!(!ui.global::<SettingsState>().get_waveform());
        p.now_track = Some(a.clone());
        // Başka şarkı için istek yok sayılır.
        p.card_wave_wanted("yt:b");
        assert_eq!(asked(&p), "");
        p.card_wave_wanted("yt:a");
        assert_eq!(asked(&p), "yt:a");
        // Seçimden çıkıldı: iptal.
        p.card_wave_done();
        assert_eq!(asked(&p), "");

        // Kart sayfası açıkken şarkı değişse de kartın şarkısı beklenir; gelince bırakılır.
        p.card_wave_wanted("yt:a");
        p.now_track = Some(b);
        p.request_peaks();
        assert_eq!(asked(&p), "yt:a");
        p.panel_core_event(&peaks("yt:b"));
        assert!(p.panel.card_track.is_some());
        p.panel_core_event(&peaks("yt:a"));
        assert!(p.panel.card_track.is_none());
        assert_eq!(asked(&p), "");
        assert_eq!(ui.global::<NowState>().get_wave_peaks().row_count(), 0);

        // Yerel dosyada dalga yoktur.
        p.now_track = Some(song(flowy_core::LOCAL_PROVIDER, "c"));
        p.card_wave_wanted(&track_key(&song(flowy_core::LOCAL_PROVIDER, "c")));
        assert_eq!(asked(&p), "");
    }

    /// Keşfet kutusuna yalnız istediği boyuttaki kapak yazılır: aynı adresin başka boyuttaki
    /// sonucu (sıra satırı) onu bulanıklaştırmaz.
    #[test]
    fn related_art_takes_only_the_size_it_asked_for() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = crate::AppWindow::new().unwrap();
        let (tx, _jobs) = crossbeam_channel::unbounded::<crate::StoreJob>();
        let p = PagesCtl::new(ui.as_weak(), tx, PathBuf::new(), 0);
        let n = ui.global::<NowState>();
        n.set_related(vec_model(vec![RelatedItem {
            art_url: "https://example.com/a.jpg".into(),
            ..RelatedItem::default()
        }]));
        let art = |side: u32| Image::from_rgba8(slint::SharedPixelBuffer::new(side, side));
        let shown = || n.get_related().row_data(0).unwrap().art.size().width;
        let px = panel_art_px();
        p.apply_panel_art(&ui, "https://example.com/a.jpg", px, &art(40));
        assert_eq!(shown(), 40);
        p.apply_panel_art(&ui, "https://example.com/a.jpg", px + 1, &art(8));
        assert_eq!(shown(), 40);
    }

    /// Mini oynatıcının dalgası "Dalga biçimi" ayarına bağlı değildir (ayar varsayılan olarak
    /// kapalıdır); ayar yalnız çalar çubuğundaki dalgayı yönetir.
    #[test]
    fn the_mini_player_gets_its_wave_while_the_setting_is_off() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = crate::AppWindow::new().unwrap();
        let (tx, jobs) = crossbeam_channel::unbounded::<crate::StoreJob>();
        let mut p = PagesCtl::new(ui.as_weak(), tx, PathBuf::new(), 0);
        let settings = ui.global::<SettingsState>();
        // Pil dostu olmayan, varsayılan başarım ayarları; dalga ayarı kapalı.
        let store = flowy_store::Store::open_in_memory().unwrap();
        crate::pages::settings::apply_ui_prefs(&ui, &crate::pages::settings::load_ui_prefs(&store));
        assert!(!settings.get_waveform() && !p.chords_battery_saver());
        let bar = || ui.global::<NowState>().get_wave_peaks().row_count();
        let asked = |p: &PagesCtl| p.panel.peaks_key.clone();
        let ready = |p: &mut PagesCtl, key: &str| {
            p.panel_core_event(&CoreEvent::Peaks {
                key: key.into(),
                peaks: Arc::new(vec![9; 400]),
            });
        };
        let (a, b) = (song("yt", "a"), song("yt", "b"));

        // Ayar ve mini kapalı: hesap yok.
        p.now_track = Some(a.clone());
        p.request_peaks();
        assert_eq!(asked(&p), "");

        // Mini açılınca çalan şarkı için istenir; çalar çubuğu boş kalır.
        set_open_for_test(true);
        p.mini_opened();
        assert_eq!(asked(&p), track_key(&a));
        ready(&mut p, &track_key(&a));
        assert_eq!(bar(), 0, "ayar kapalıyken çalar çubuğunda dalga");
        // Şarkı değişince de.
        p.now_track = Some(b.clone());
        p.request_peaks();
        assert_eq!(asked(&p), track_key(&b));
        // Yerel dosyada istenmez.
        p.now_track = Some(song(flowy_core::LOCAL_PROVIDER, "c"));
        p.request_peaks();
        assert_eq!(asked(&p), "");

        // Kapanınca süren hesap bırakılır.
        p.now_track = Some(b.clone());
        p.request_peaks();
        set_open_for_test(false);
        p.mini_closed();
        assert_eq!(asked(&p), "");

        // Oyun modunda hesap yok; mini açıksa ayar kapalıyken de kayıtlı dalga okunur.
        let _ = jobs.try_iter().count();
        crate::game::set_ui_quiet(true);
        p.request_peaks();
        assert_eq!((asked(&p).as_str(), jobs.try_iter().count()), ("", 0));
        set_open_for_test(true);
        p.mini_opened();
        let read = jobs.try_iter().count();
        crate::game::set_ui_quiet(false);
        assert_eq!((asked(&p).as_str(), read), ("", 1));
        // Oyundan çıkınca hesap istenir.
        p.game_quiet(false);
        assert_eq!(asked(&p), track_key(&b));

        // Ayar açık: çalar çubuğu dolar ve mini kapanması hesabı bozmaz.
        settings.set_waveform(true);
        p.waveform_changed(true);
        ready(&mut p, &track_key(&b));
        assert!(bar() > 0);
        set_open_for_test(false);
        p.mini_closed();
        assert_eq!(asked(&p), track_key(&b));
        assert!(bar() > 0);
        // Ayar kapatılınca çubuk hemen boşalır.
        settings.set_waveform(false);
        p.waveform_changed(false);
        assert_eq!((asked(&p).as_str(), bar()), ("", 0));
    }
}
