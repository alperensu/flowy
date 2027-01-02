//! UI iş parçacığındaki sayfa durumu: veri yükleme (ağ/disk başka iş parçacığında), sonuçların
//! nesil numarasıyla süzülmesi, tembel küçük resimler, bağlam menüsü, iletişim kutuları ve
//! sözler.
//!
//! Kural: bu modül `bridge::with_shell`i yalnız arayüz geri çağrılarından çağırır; çekirdek
//! olayları (`on_core_event`) içinden asla (Shell o sırada ödünç alınmıştır).

mod add_ctl;
mod artist_ctl;
mod automatic_ctl;
mod cards_ctl;
mod crash_ctl;
mod dl_ctl;
mod drag_ctl;
mod enrich_ctl;
mod lan_ctl;
mod list_tools_ctl;
mod local_ctl;
mod menu_ctl;
pub(crate) use menu_ctl::fold;
mod panel_ctl;
mod personal_ctl;
mod reading_ctl;
mod save_ctl;
mod search_ctl;
mod statistics;
pub(crate) use cards_ctl::card_closed;

/// Görsel testler için: gerçek yerel liste menüsü modeli (ana girişler ve her girişin alt
/// menüsü). Klasör "Arşiv" içinde, indirme boşta, paylaşma bağlantısı var.
#[doc(hidden)]
pub fn local_menu_for_visual_tests() -> (Vec<VisualMenuEntry>, Vec<Vec<VisualMenuEntry>>) {
    let m = menu_ctl::card_menu_model(&menu_ctl::CardFacts {
        kind: "local".into(),
        dl: menu_ctl::DlFact::Idle,
        in_folder: true,
        yt_linked: true,
        pinned: true,
        lists: vec![(2, "Yol".into()), (3, "Spor".into())],
        folders: vec![(1, "Arşiv".into())],
        link: Some("https://music.youtube.com/playlist?list=PL1".into()),
        ..Default::default()
    });
    let plain = |e: &MenuEntry| VisualMenuEntry {
        label: e.label.to_string(),
        action: e.action,
        icon: e.icon.to_string(),
        group: e.group,
        shortcut: e.shortcut.to_string(),
        submenu: e.submenu,
        active: e.active,
        danger: e.danger,
        enabled: e.enabled,
    };
    (
        m.entries.iter().map(plain).collect(),
        m.subs
            .iter()
            .map(|s| s.iter().map(plain).collect())
            .collect(),
    )
}

/// `MenuEntry`nin düz kopyası (görsel testin kendi Slint türüne çevrilir).
#[doc(hidden)]
pub struct VisualMenuEntry {
    pub label: String,
    pub action: i32,
    pub icon: String,
    pub group: i32,
    pub shortcut: String,
    pub submenu: bool,
    pub active: bool,
    pub danger: bool,
    pub enabled: bool,
}

use crate::i18n::{t, tf, tn};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use crossbeam_channel::Sender;
use flowy_audio::PlaybackState;
use flowy_chords::display::transpose_label;
use flowy_chords::voicings::Instrument;
use flowy_core::{
    AppCommand, CollectionKind, ControllerHandle, CoreEvent, Join, QueueSource, track_key,
};
use flowy_import::counter::{self, CounterPermit};
use flowy_plugin_api::{LyricsLine, MetadataProvider, Track};
use flowy_store::{EntryRef, PinKind, PlaylistEntry, Store, TopKind};
use slint::{ComponentHandle, Image, Model, ModelRc, SharedString, VecModel};

use self::artist_ctl::{LIKED_LIST, RELEASE_LIST};
use self::dl_ctl::{DlState, DlTarget};
use self::search_ctl::personalized;
use super::chords_ui::{ChordsPanel, Phase};
use super::detail::{ArtistStatsVm, ChipVm, DetailVm, album_vm, artist_vm, local_vm, playlist_vm};
use super::discography::{ArtistView, Discography};
use super::home::{
    ArtistSet, GENRES, HomeRaw, MAX_GENRE_SEARCHES, SeedArtist, ShelfVm, TOP_ARTIST_DAYS,
    TOP_ARTIST_LIMIT, compose_remote, dedup_recent, fetch_artist_pages, fetch_ids,
    hidden_after_load, history_weight, home_shelves, leave_picker, merge_seeds, needs_onboarding,
    onboard_after_fetch, personal_feed, picker_shelves, primary_artist, taste_artists,
    visible_recent,
};
use super::library::{
    LibraryFilter, LibraryInput, PIN_META_SCOPE, PinMeta, clean_name, library_cards,
    liked_playlist_name, pin_meta_key, sort_from_index,
};
use super::lyrics::{
    MAX_OFFSET_MS, adjusted_active_line, instrumental_gap, lyric_seek_position, offset_label,
    step_offset, word_beat,
};
pub use super::lyrics::{lyric_prefix, lyric_slice};
use super::playlist::{
    PlaylistSort, SortField, lan_sort_setting, sort_setting, sorted_entries, sorted_order,
};
use super::search::{DEBOUNCE, debounce_key, search_tabs};
use super::settings::{
    CROSSFADE_KEY, NORMALIZE_KEY, apply_motion, apply_ui_prefs, backdrop_value, clear_dir,
    crossfade_label, crossfade_ms, dir_size, format_bytes, load_ui_prefs, perf_from_ui,
    shell_prefs, sleep_option,
};
use super::{
    FOLDER_PREFIX, LARGE_ART_PX, LOCAL_PREFIX, LyricsTracker, LyricsView, MenuAction, MenuEffect,
    NOW_ART_PX, PALETTE_TRACKS, PaletteTarget, PlaylistRoute, SmartEntry, SmartPlaylist,
    card_art_px, card_route, lyric_text, menu_effect, menu_entries_with, move_selection,
    palette_items_for, personal, track_row,
};
use crate::bridge::{post, with_shell};
use crate::images::ThumbLoader;
use crate::meta::{Meta, guarded};
use crate::prefs::{CoverBackground, ImageCacheSize, Preset};
use crate::selection::Selection;
use crate::window::{Backdrop, BackdropResult};
use crate::{
    AppState, AppWindow, AudioState, CardItem, DetailState, DialogState, FeedbackFit,
    FeedbackState, HiddenArtistRow, HomeState, LibraryState, MenuEntry, MenuState, NowState, Page,
    PaletteItem, PaletteState, SearchState, SeedChip, Settings, SettingsState, Shelf, StatChip,
    StoreJob, TrackRow, keys, warn,
};

/// Sayfa solma süresinin (router.slint `Motion.fast`) üstüne pay: kapaklar bundan sonra bırakılır.
const PAGE_FADE_MARGIN: Duration = Duration::from_millis(160);
/// Uzak detay sayfaları (albüm/sanatçı/liste) bellekte tutulur: geri dönüş anında.
const DETAIL_CACHE: usize = 6;
/// Ana sayfa bu süreden eskiyse sayfaya dönüldüğünde yenilenir.
const HOME_TTL: Duration = Duration::from_secs(15 * 60);

/// İlk açılış seçicisinde gösterilen en çok arama sonucu ve seçilebilecek sanatçı.
const SEED_RESULTS: usize = 6;
const SEED_PICK_LIMIT: usize = 10;
/// Ana sayfa ağdan alınamadıysa sayfaya dönüşte bu süre yeniden istenmez ("Yeniden dene"
/// her zaman ister).
const HOME_FAIL_BACKOFF: std::time::Duration = std::time::Duration::from_secs(60);
/// Liste seçici: 200 + dizin; 199 yeni liste.
const PICK_NEW: i32 = 199;
const PICK_BASE: i32 = 200;
/// Ortak hesap listelerinin menü eylemleri `PICK_ACCOUNT_BASE + sıra`.
const PICK_ACCOUNT_BASE: i32 = 100_000;
/// Yerel listeler `PICK_BASE..PICK_ACCOUNT_BASE` aralığında kalır; bilgisayar listeleriyle asla
/// aynı eylem kimliğini paylaşmaz (fazlası menüye alınmaz).
const PICK_LOCAL_MAX: usize = (PICK_ACCOUNT_BASE - PICK_BASE) as usize;

/// Yerel liste `i`'nin menü eylemi; aralık doluysa `None`.
fn pick_local_action(i: usize) -> Option<i32> {
    (i < PICK_LOCAL_MAX).then(|| PICK_BASE + i as i32)
}

/// Bilgisayar listesi `i`'nin menü eylemi.
fn pick_account_action(i: usize) -> Option<i32> {
    i32::try_from(i)
        .ok()
        .and_then(|i| PICK_ACCOUNT_BASE.checked_add(i))
}
/// Telefon: bilgisayardaki (ortak hesap) listelerden yeni biri.
const PICK_NEW_ACCOUNT: i32 = 198;
/// Hesap listesindeki satırı taşıma eylemleri (şarkı menüsü) ve liste menüsü eylemleri.
const ACCT_MOVE_TOP: i32 = 6000;
const ACCT_MOVE_UP: i32 = 6001;
const ACCT_MOVE_DOWN: i32 = 6002;
const ACCT_LIST_RENAME: i32 = 6010;
const ACCT_LIST_DELETE: i32 = 6011;
/// "Başka kayıt seç" menüsü: "Varsayılana dön" girişi ve aday satırları.
const ALT_RESET: i32 = 199;
const ALT_BASE: i32 = 200;

const AUDIO_CACHE_PRESETS: [u64; 5] = [1 << 28, 1 << 30, 2 << 30, 5 << 30, 10 << 30];

/// Ortak hesap listesinin satırı: satır oluşturulurken taşınan kimlikler.
#[derive(Clone, Debug)]
pub(crate) struct AccountRow {
    host: String,
    playlist: String,
    index: usize,
    uid: String,
}

/// Açık ortak hesap listesinin satır anahtarları ve giriş kimlikleri (satırlarla aynı okuma).
#[derive(Clone, Debug, Default)]
pub(crate) struct AccountRows {
    host: String,
    playlist: String,
    /// (`track_key`, giriş kimliği), `lists["detail"]` ile aynı sırada.
    rows: Vec<(String, Option<String>)>,
}

#[derive(Clone)]
enum MenuCtx {
    /// Telefon: açık hesap listesinin "…" menüsü.
    AccountList {
        playlist: String,
    },
    Bulk {
        tracks: Vec<Track>,
        /// Yerel listede seçili satırlar (konum + satır kimliği), menü açılırken.
        rows: Vec<EntryRef>,
        playlist: Option<i64>,
        queue: Option<usize>,
    },
    PlaylistExport {
        title: String,
        tracks: Vec<Track>,
    },
    Track {
        track: Track,
        list: String,
        index: usize,
        /// Etiket alt menüsündeki etiketler (giriş sırasıyla; menü açılırken anlık görüntü).
        tags: Vec<String>,
        /// Yerel listede: menü açılırken listenin kimliği ve satırın referansı. Kaldırma bu
        /// satırı hedefler (dizin sonradan yenilenen listede başka satırı gösterebilir).
        row: Option<(i64, EntryRef)>,
        /// Ortak hesap listesinde: satır oluşturulurken taşınan bilgisayar, liste ve giriş
        /// kimliği (UID). Çıkarma/taşıma bu kimliği hedefler; dizinden yeniden çözülmez.
        acct: Option<AccountRow>,
    },
    Card(CardItem, Box<menu_ctl::CardSubs>),
    PickPlaylist {
        tracks: Vec<Track>,
        lists: Vec<(i64, String)>,
        /// Ortak hesap bilgisayarının listeleri (bilgisayar, kimlik, ad); menüde telefon listelerinden sonra.
        account: Vec<(String, String, String)>,
    },
    /// "Başka kayıt seç": aynı şarkının adayları (aday sırası = menü sırası).
    OtherRecording {
        track: Track,
        candidates: Vec<flowy_core::Candidate>,
    },
    /// Başlıktaki İndir düğmesinin menüsü (iniyorken / indirilmişken).
    Download {
        target: DlTarget,
        tracks: Vec<Track>,
    },
}

/// Telefon menüsünün başlığındaki ikinci satır: şarkıda "sanatçı • albüm", kartta alt yazı.
fn menu_subtitle(ctx: &MenuCtx) -> String {
    match ctx {
        MenuCtx::Track { track, .. } => {
            let artists = track.artist_line();
            match track.album.as_ref().filter(|a| !a.name.is_empty()) {
                Some(album) if !artists.is_empty() => format!("{artists} • {}", album.name),
                Some(album) => album.name.clone(),
                None => artists,
            }
        }
        MenuCtx::Card(card, _) => card.subtitle.to_string(),
        _ => String::new(),
    }
}

enum RawDetail {
    Album(flowy_plugin_api::Album),
    Artist(flowy_plugin_api::Artist),
    Playlist(flowy_plugin_api::Playlist),
}

enum DialogCtx {
    NewPlaylist {
        add: Vec<Track>,
    },
    /// Telefon: bilgisayardaki (ortak hesap) yeni liste; `add` oluşunca içine konacak şarkılar.
    NewAccountPlaylist {
        add: Vec<Track>,
    },
    /// Telefon: bilgisayardaki listenin yeni adı (liste kimliği).
    RenameAccountPlaylist(String),
    NewFolder,
    /// Bu klasörün içinde alt klasör oluştur.
    NewSubfolder(i64),
    /// Klasör oluştur ve bu listeyi içine taşı (kenar çubuğu menüsü).
    NewFolderFor(i64),
    Rename(i64),
    Delete(i64),
    /// Liste araçlarının seçim kutuları (`list_tools_ctl.rs`).
    Tool(list_tools_ctl::ToolDialog),
    ClearStats,
    ClearAudioCache,
    ResetSettings,
    CounterConsent,
    DeleteDownloads,
    /// "Flowy geçen sefer çöktü/dondu": bekleyen rapor dosyaları.
    CrashReport(Vec<std::path::PathBuf>),
    /// Büyük sürükle-bırak eklemesi onayı (`drag_ctl.rs`).
    BigAdd {
        add: drag_ctl::Add,
        tracks: Vec<Track>,
    },
    /// Şarkıya not ekle / düzenle (boş kayıt notu siler).
    Note(Track),
    /// Şarkıya yeni etiket yaz (var olan etiketler yazarken önerilir).
    NewTag(Track),
    /// Ayarlar > Kitaplık: etiketi yeniden adlandır (eski görünen ad).
    RenameTag(String),
    DeleteTag(String),
    /// Bütün puan, not ve etiketleri sil.
    ClearPersonal,
    /// "Şarkı ayrıntıları": Onay düğmesi video kimliğini panoya kopyalar.
    TrackDetails {
        id: String,
    },
    /// Ekolayzer eğrisini adlı ayar olarak kaydet.
    SaveEqPreset,
    RenameEqPreset(String),
    DeleteEqPreset(String),
}

/// Ayarlar > Ses > Kayıtlı ayarlar için iletişim kutusu işlemi.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EqPresetAction {
    Save,
    Rename,
    Delete,
}

struct LocalPlaylistView {
    name: String,
    entries: Vec<PlaylistEntry>,
    /// Görünen sıradaki satırlar (konum + satır kimliği). Silme ve taşıma satırı kimliğiyle
    /// bulur: telefon satır taşıyınca aynı konumlar başka satırlara geçer.
    rows: Vec<EntryRef>,
    sort: PlaylistSort,
}

/// UI tarafı küçük resim önbelleği (LRU). Sınır görsel önbellek ayarından gelir
/// (`prefs::ImageCacheSize::ui_bytes`); asıl önbellek `ImageCache`te (bellek+disk).
struct ArtCache {
    map: HashMap<(String, u32), Image>,
    order: VecDeque<(String, u32)>,
    bytes: usize,
    limit: usize,
}

impl ArtCache {
    /// LRU: okunan öğe en yeni olur.
    fn get(&mut self, k: &(String, u32)) -> Option<Image> {
        let img = self.map.get(k).cloned()?;
        if let Some(pos) = self.order.iter().position(|o| o == k) {
            let key = self.order.remove(pos)?;
            self.order.push_back(key);
        }
        Some(img)
    }

    fn new(limit: usize) -> ArtCache {
        ArtCache {
            map: HashMap::new(),
            order: VecDeque::new(),
            bytes: 0,
            limit,
        }
    }

    fn set_limit(&mut self, limit: usize) {
        self.limit = limit;
        self.evict();
    }

    fn put(&mut self, k: (String, u32), img: Image) {
        let size = img.size();
        let b = (size.width * size.height * 4) as usize;
        if self.map.insert(k.clone(), img).is_none() {
            self.order.push_back(k);
            self.bytes += b;
        }
        self.evict();
    }

    fn evict(&mut self) {
        while self.bytes > self.limit {
            let Some(old) = self.order.pop_front() else {
                break;
            };
            if let Some(img) = self.map.remove(&old) {
                let s = img.size();
                self.bytes = self.bytes.saturating_sub((s.width * s.height * 4) as usize);
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SongLinkToken {
    revision: u64,
    route_gen: u64,
    search_gen: u64,
    suggest_gen: u64,
}

pub struct PagesCtl {
    ui: slint::Weak<AppWindow>,
    meta: Option<Meta>,
    automatic: automatic_ctl::State,
    panel: panel_ctl::PanelState,
    reading: reading_ctl::ReadingState,
    pending_song_link: Option<String>,
    song_link_revision: u64,
    /// Bağlantıyla açılan şarkı: (arama sırası, parça). O aramanın ilk satırı olur.
    pinned_search_track: Option<(u64, Track)>,
    /// Ağ istemcisi (YtMusic/Meta) kurulamadı; sayfalar hata + "Yeniden dene" gösterir.
    meta_failed: bool,
    /// Arka ucu yeniden kurmayı dener (main.rs'den verilir).
    core_retry: Option<std::rc::Rc<dyn Fn()>>,
    handle: Option<ControllerHandle>,
    store_tx: Sender<StoreJob>,
    blocked_tracks: Vec<Track>,
    statistics: statistics::Statistics,
    images_dir: PathBuf,
    /// Veritabanı klasörü ("Veri klasörünü aç").
    data_dir: Option<PathBuf>,
    offline_cache: Option<Arc<flowy_core::MediaCache>>,
    offline_seq: u64,
    thumbs: Option<ThumbLoader>,
    art: ArtCache,
    pending: HashSet<(String, u32)>,
    /// Bekleyen kapak istekleri; `bool` = kalıcı (kuyruk/palet satırı, sayfa değişince atlanmaz).
    art_batch: Vec<((String, u32), bool)>,
    art_timer_armed: bool,
    /// Oyun modu: söz satırı vurgusu güncellenmez (konum tutulur, çıkışta uygulanır).
    game_quiet: bool,
    /// What the core was last told about measuring beats.
    beat_quiet: std::cell::Cell<Option<bool>>,
    /// Satır listeleri: liste kimliği → şarkılar ("search", "detail").
    lists: HashMap<&'static str, Vec<Track>>,
    /// Açık ortak hesap listesinin satırlarıyla aynı okumadan gelen giriş kimlikleri.
    account_rows: Option<AccountRows>,
    /// Telefon: "Bu listeye ekle" sayfası ve liste düzenleme kipi.
    add: add_ctl::AddState,
    edit: add_ctl::EditState,
    /// Kart kimliği → (raf şarkıları, dizin): ana sayfadaki şarkı kartları çalınır.
    card_tracks: HashMap<String, (Vec<Track>, usize)>,
    palette_targets: Vec<PaletteTarget>,
    liked: HashSet<String>,
    /// Bağlı bilgisayarların beğenileri (`sağlayıcı:kimlik`; yalnız Android): telefonun kendi
    /// beğenilerine eklenmez, yalnız kalp ve Beğenilenler görünümünde sayılır.
    liked_mirror: Arc<HashSet<String>>,
    /// `load_liked` okumaları ile `LikedChanged` olaylarının sırası.
    liked_sync: super::library::LikedSync,
    route: (Page, String),
    route_gen: u64,
    /// Ziyareti yazılan son sayfa açılışı (`route_gen`).
    visit_gen: u64,
    /// Sayfa değişince artar; aynı sayfanın tazelenmesi (`route_gen`i de artırır) bunu değiştirmez.
    page_gen: u64,
    /// İçeriği ekranda olan detay sayfası: yeniden yüklenmesi tazelemedir, sayfa boşaltılmaz.
    detail_shown: Option<(Page, String)>,
    /// Sayfa değişince detail_shown sıfırlanır, ancak ham satırlar ve arayüz alanları kalır.
    account_detail: bool,
    /// Kitaplığın çevrimdışı listesinin gösterildiği sayfa açılışı (`page_gen`).
    offline_shown: Option<u64>,
    search_gen: u64,
    /// "Daha fazla göster" ile alınan ek sayfa sayısı (son aramaya ait).
    search_more_pages: usize,
    /// Ağ sonucu gösterilen ve (ondan önce) kendi şarkıların gösterildiği son arama
    /// (`search_gen`).
    search_shown: u64,
    search_own_shown: u64,
    /// Son aramada ağ yanıt vermedi: listede yalnız kendi şarkıların var.
    search_failed: bool,
    /// Son arama gönderildiğinde müzik servisi hazır değildi: hazır olunca yinelenir.
    search_waits_for_meta: bool,
    /// İsteği yoldayken bağlantının geri geldiği arama (`search_gen`; 0: yok).
    search_net_back: u64,
    /// Aynısı açık hızlı arama için.
    palette_waits_for_meta: bool,
    /// Dizin hazır olmadığından ağ sonucu önce sağlayıcının sırasıyla gösterilen arama.
    search_early_shown: u64,
    /// Sonuçlar gösterilirken seçilen sekme; şimdiki farklıysa kullanıcı değiştirmiştir.
    search_tab: i32,
    /// Paletin sonuçlarının ait olduğu sorgu.
    palette_query: String,
    suggest_gen: u64,
    palette_gen: u64,
    search_timer: slint::Timer,
    palette_timer: slint::Timer,
    /// Çizim arka ucu ayarı değişince 600 ms sonra otomatik yeniden başlatır.
    restart_timer: slint::Timer,
    restart_gate: crate::restart::RestartGate,
    restart_clock: std::time::Instant,
    home_loaded: Option<std::time::Instant>,
    home_loading: bool,
    /// Son başarılı ana sayfa verisi (ham): gizleme, "Geri al" ve genel liste ayarı ağsız
    /// yeniden uygulanır; önbellek tazeyken "Son çalınanlar" da bununla yeniden kurulur.
    home_raw: Option<HomeRaw>,
    /// Gösterilen "Son çalınanlar" (gizleme süzgecinden önce).
    home_recent: Vec<Track>,
    home_hidden: Vec<flowy_store::HiddenArtist>,
    home_show_generic: bool,
    /// Ana sayfa dışındayken gizleme/ayar değişti: dönüşte raflar yeniden kurulur.
    home_dirty: bool,
    /// Ana sayfa tercihleri veya dinleme geçmişi temizlendiğinde değişir. Yükleme
    /// sürerken değişirse eski sonuç bekleyen yenilemeyi silemez.
    home_pref_gen: u64,
    /// Gizleme kaldırıldı ya da eklendi, kişiselleştirme ayarı değişti: zevk profili ve
    /// benzerler sonraki girişte yeniden alınır (önbellek taze olsa da).
    home_refetch: bool,
    /// Hesap oturumu değişince (giriş, çıkış) artar: önceki oturumla başlayan yükleme atılır.
    home_account_gen: u64,
    /// Yükleme sürerken kitaplık aktarıldı: biter bitmez yeniden yüklenir.
    home_reload_after: bool,
    /// Son başarısız ağ yüklemesi: kısa süre içinde sayfaya dönüşte yeniden istenmez.
    home_failed_at: Option<std::time::Instant>,
    /// İlk açılış seçicisi gösteriliyor: sayfaya dönüş onu yeniden kurmaz (yalnız "Devam
    /// et", "Geç" ya da "Yeniden dene" yükler). Kullanıcı seçiciye dokunmadıysa ve bu arada
    /// dinleme geçmişi oluştuysa ya da hesap bağlandıysa dönüşte öneriler yüklenir.
    home_picker: bool,
    /// Seçici açıldığında hesap bağlı görünüyor muydu (süresi dolmuş oturum).
    home_picker_account: bool,
    /// Ana sayfa kartı (`tür|kimlik`) → gizlenecek ana sanatçı (kimlik, ad).
    home_card_artists: HashMap<String, (Option<String>, String)>,
    /// İlk açılış seçicisi: son sanatçı araması, seçilenler ve arama nesli.
    seed_results: Vec<flowy_plugin_api::ArtistSummary>,
    seed_picked: Vec<SeedArtist>,
    seed_gen: u64,
    seed_timer: slint::Timer,
    /// Gösterilen "Son çalınanlar" rafının şarkı anahtarları (değişmediyse model yenilenmez).
    home_recent_keys: Vec<String>,
    detail_cache: VecDeque<((Page, String), DetailVm)>,
    detail_art_url: String,
    /// Kapağın istendiği adres ve boyut. Aynı adresin başka boydaki sonucu (satır, kart)
    /// kapağın yerine geçmez.
    detail_art_req: (String, u32),
    /// Telefon: büyük liste kapağı (`phone_detail_art`).
    phone_art: bool,
    /// Ana sayfadaki akıllı listeler ve kapakları (şarkı sayısı yetmeyenler yok).
    home_smart: Vec<SmartEntry>,
    /// Sanatçı sayfasının dinleyici sayıları (tembel yüklenir).
    artist_stats: ArtistStatsVm,
    detail_source: Option<QueueSource>,
    /// Ekli sayfanın eklenme yeniliği sıraları (karıştırma yeni eklenenlere hafifçe yönelir).
    detail_recency: HashMap<String, f32>,
    /// Sıradaki `show_detail` satırlarının "Eklenme tarihi" metinleri (yerel liste).
    detail_added: Vec<String>,
    /// Çalan kuyruğun kaynağı ve çalma durumu (detay sayfasındaki "Çal" düğmesi için).
    now_source: Option<QueueSource>,
    now_state: PlaybackState,
    /// Hazır ayar uygulanırken ayar yazıları burada toplanır, tek işlemde yazılır.
    batch: std::cell::RefCell<Option<Vec<(&'static str, serde_json::Value)>>>,
    detail_pin: Option<(PinKind, String, PinMeta)>,
    /// Açık detay sayfasının adı ve kapağı: "çalınan kaynak" kaydı (kenar çubuğu) için.
    detail_meta: Option<PinMeta>,
    local_view: Option<LocalPlaylistView>,
    /// Açık "Yerel müzik" sayfasının satırları ve sıralaması (`local_ctl.rs`).
    local_lib: Option<local_ctl::LocalLibView>,
    /// Bağlı bilgisayarlardan gelen şarkıların çevrimdışı kopya durumu (şarkı anahtarı → kod,
    /// ilerleme).
    lan_dl: HashMap<String, (i32, f32)>,
    /// Bulunamayan yerel dosyaların kimlikleri (satırlar soluk gösterilir, çalınmaz).
    local_missing: HashSet<String>,
    /// Yerel arama sayacı: geç gelen eski sonuç yenisinin yerine yazılmaz.
    local_search_gen: u64,
    /// "Kaldığın yerden devam et" çipinin şarkısı (`list_tools_ctl.rs`).
    resume_track: Option<Track>,
    playlist_selection: Selection,
    multi_selection: Selection,
    multi_list: String,
    detail_sort: PlaylistSort,
    unsorted_detail: Option<DetailVm>,
    /// Bağlı bilgisayarın açık sayfası, bilgisayardaki sırasıyla (sıralama yalnız görünümdür).
    lan_view: Option<lan_ctl::LanListView>,
    #[cfg(test)]
    test_lan: Option<std::sync::Arc<crate::lan_service::LanService>>,
    /// Detay sayfası ağ istemcisi hazır olmadan açıldı; `set_meta` gelince yüklenir.
    detail_waiting: bool,
    /// Son ağ detay isteği hata verdi (çevrimdışı olası): indirilmiş koleksiyonlar ağı
    /// beklemeden yerelden açılır, ağ yanıtı gelirse tam görünümle değişir.
    detail_net_down: bool,
    /// Ağ yanıtı (başarılı ya da hatalı) işlenen son detay isteği.
    detail_net_done: u64,
    menu: Option<MenuCtx>,
    /// Her menü açılışında/kapanışında artar: geç gelen Store sonucu eski menüyü açmasın.
    menu_gen: u64,
    /// Açık menünün alt menüleri (ana giriş sırasıyla).
    menu_subs: Vec<Vec<MenuEntry>>,
    /// Telefon "Kaydedildiği çalma listesi" sayfası (save_ctl.rs).
    save: save_ctl::SaveState,
    enrich: enrich_ctl::EnrichSlot,
    dialog: Option<DialogCtx>,
    prompt_timer: slint::Timer,
    session_start: std::time::Instant,
    feedback_form: FeedbackForm,
    counter_private: bool,
    now_stats_gen: u64,
    now_mine: Option<u64>,
    prompt_job: bool,
    /// Sorulmayı bekleyen çökme/donma raporları ve gönderme tercihi.
    crash_pending: Vec<std::path::PathBuf>,
    crash_pref: crate::reports::CrashPref,
    lib_folder: Option<i64>,
    /// Kişisel veri (puan, not, etiket), `provider:id` anahtarıyla; Store'dan okunur.
    personal: HashMap<String, flowy_store::TrackPersonal>,
    /// Kullanılan etiketler ve şarkı sayıları (alfabetik).
    tag_counts: Vec<flowy_store::TagCount>,
    /// Kitaplık > Etiketler süzgecinde seçili etiketler (görünen ad).
    tag_filter: Vec<String>,
    /// Açık klasörün üst klasörü ("Geri" oraya döner).
    lib_folder_parent: Option<i64>,
    now_track: Option<Track>,
    now_key: String,
    now_art_url: String,
    /// Yüksek çözünürlüklü Şimdi Çalıyor kapağı alınamazsa denenecek adres.
    now_art_fallback: Option<String>,
    lyrics: LyricsTracker,
    lyric_lines: Vec<LyricsLine>,
    lyric_index: i32,
    lyric_offset: i64,
    lyric_offset_ready: bool,
    lyric_track_gen: u64,
    lyric_position: u64,
    /// İndirme durumu: izleyici, arayüz yazım toplayıcısı, çevrimdışı bayrağı, İndirilenler listesi.
    dl: DlState,
    chords: ChordsPanel,
    /// Arayüze en son yazılan şerit sırası (konum olayları yalnız değişince yazar).
    chords_published_index: i32,
    /// Şeridin şu an arayüzde olan sayfası (çok uzun parçalarda şerit kayar).
    chords_strip_page: usize,
    /// Sürükle-bırak: başlarken alınan yük (bırakınca uygulanır).
    drag: Option<drag_ctl::DragPayload>,
    /// Sanatçı sayfası: diskografi, yayınların şarkıları, görünüm konumları.
    artist: artist_ctl::ArtistCtl,
}

thread_local! {
    static PAGES: RefCell<Option<Rc<RefCell<PagesCtl>>>> = const { RefCell::new(None) };
}

/// Kütüphanede en fazla kaç öğe sabitlenebilir (`flowy_store` sınırıyla aynı).
const PIN_LIMIT: usize = 4;

/// Sabitleme hatasının kullanıcı metni: sınır doluysa sınırı, değilse genel hatayı söyler.
fn pin_error_text(st: &Store, want: bool) -> &'static str {
    let full = st.pinned().is_ok_and(|v| v.len() >= PIN_LIMIT);
    if want && full {
        t("En fazla 4 öğe sabitlenebilir")
    } else {
        t("Sabitleme kaydedilemedi")
    }
}

/// UI iş parçacığında sayfa durumuna erişim.
/// Ağ bu kadar sürede yanıt vermezse indirilmiş koleksiyonun yerel listesi açılır.
const DETAIL_LOCAL_AFTER: Duration = Duration::from_millis(1500);

/// İndirilmiş bir koleksiyonun ayrıntı sayfasının nasıl yükleneceği.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DetailPlan {
    /// Ağ gerekmez ya da yok: yalnız yerel kayıt (ağ gelince `set_meta` yeniden yükler).
    LocalOnly,
    /// Çevrimdışı olası: yerel hemen, ağ yanıtı gelirse tam görünüm.
    LocalThenNet,
    /// Ağ önce; yerel yalnız geç kalırsa ya da hata verirse.
    Net,
}

fn detail_plan(known_offline: bool, meta_ready: bool, net_down: bool) -> DetailPlan {
    if known_offline || !meta_ready {
        DetailPlan::LocalOnly
    } else if net_down {
        DetailPlan::LocalThenNet
    } else {
        DetailPlan::Net
    }
}

pub fn with_pages(f: impl FnOnce(&mut PagesCtl)) {
    let p = PAGES.with(|p| p.borrow().clone());
    let Some(p) = p else { return };
    match p.try_borrow_mut() {
        Ok(mut p) => f(&mut p),
        // Yeniden giriş: iş düşer; sessiz kalmasın ki yarım kalan güncellemeler izlenebilsin.
        Err(_) => warn("sayfa durumu meşgul, güncelleme atlandı".to_string()),
    }
}

/// Sürükleme sürerken bekleyen sıra yenilemesinin yeniden deneme aralığı.
const ORDER_RETRY: std::time::Duration = std::time::Duration::from_millis(500);

/// `then`i `busy` yanlış olunca çalıştırır (arayüz iş parçacığı): sürükleme sürerken satırlar
/// imlecin altından kaymaz.
fn when_still(busy: impl Fn() -> bool + 'static, then: impl FnOnce() + 'static) {
    if busy() {
        slint::Timer::single_shot(ORDER_RETRY, move || when_still(busy, then));
    } else {
        then();
    }
}

/// Başka iş parçacığından sayfa durumuna iş gönderir.
pub fn post_pages(f: impl FnOnce(&mut PagesCtl) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || with_pages(f));
}

fn toast(msg: &'static str) {
    post(move |sh| sh.show_toast(msg));
}

/// Satır çıkarma bitti (depo iş parçacığında): geçmiş adımı, yenileme ve "Geri al" bildirimi.
fn rows_removed(id: i64, result: anyhow::Result<flowy_store::PlaylistChange<Vec<PlaylistEntry>>>) {
    match result {
        Ok(change) => post_pages(move |p| {
            let entries = change.value;
            p.record_list_edit(id, change.before, change.after);
            let count = entries.len();
            p.refresh_playlist_after_edit(id);
            with_shell(|sh| {
                sh.show_undo_toast(
                    &tn("{n} şarkı listeden çıkarıldı", count),
                    move || {
                        // The toast runs inside Shell's borrow; restore on the next event-loop turn.
                        post_pages(move |p| p.restore_playlist_rows(id, entries));
                    },
                )
            });
        }),
        Err(err) => {
            warn(format!("listeden çıkarılamadı: {err:#}"));
            list_edit_toast(&err, t("Şarkılar listeden çıkarılamadı"));
            post_pages(move |p| p.refresh_playlist_after_edit(id));
        }
    }
}

/// Satır düzenlemesi reddedildiyse (başka cihaz listeyi değiştirdi: [`flowy_store::ListChanged`])
/// kendi uyarısı, başka bir hatada `fallback` gösterilir. Çağıran listeyi yeniler.
pub(super) fn list_edit_toast(err: &anyhow::Error, fallback: &'static str) {
    if err.downcast_ref::<flowy_store::ListChanged>().is_some() {
        toast(list_changed_text());
    } else {
        toast(fallback);
    }
}

/// "Liste başka cihazda değişti" uyarısı.
pub(super) fn list_changed_text() -> &'static str {
    t("Liste başka bir cihazda değişti; yenilendi, tekrar dene.")
}

fn toast_owned(msg: String) {
    post(move |sh| sh.show_toast(&msg));
}

fn spotify_cache_key(channel_id: &str) -> String {
    format!("artist-stats:spotify:{channel_id}")
}

fn youtube_monthly_cache_key(channel_id: &str) -> String {
    format!("artist-stats:ytm-monthly:{channel_id}")
}

/// Public audience figures (Spotify, YouTube Music monthly) are cached this long, "not found" too.
const AUDIENCE_TTL_SECS: i64 = 7 * 24 * 3600;
/// Upper bound for the YouTube Music monthly-audience request.
const YT_MONTHLY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(6);
/// Upper bound for the whole MusicBrainz → Spotify lookup chain.
const SPOTIFY_LOOKUP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// Which audience figure a finished request belongs to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum StatKind {
    Spotify,
    YoutubeMonthly,
    Flowy,
}

impl StatKind {
    /// Cache key and lifetime of the figure.
    fn cache(self, id: &str) -> (String, i64) {
        match self {
            StatKind::Spotify => (spotify_cache_key(id), AUDIENCE_TTL_SECS),
            StatKind::YoutubeMonthly => (youtube_monthly_cache_key(id), AUDIENCE_TTL_SECS),
            StatKind::Flowy => (flowy_cache_key(id), 600),
        }
    }
}

/// Which public audience requests are still needed: (Spotify, YouTube Music monthly).
/// A switched-off Spotify lookup is never made; cached answers (even "not found") are not asked again.
fn audience_requests(
    spotify_on: bool,
    spotify: Option<Option<u64>>,
    youtube_monthly: Option<Option<u64>>,
) -> (bool, bool) {
    (spotify_on && spotify.is_none(), youtube_monthly.is_none())
}

/// Cached (Spotify, YouTube Music monthly, Flowy) figures of an artist page.
type CachedAudience = (
    Option<Option<u64>>,
    Option<Option<u64>>,
    Option<Option<u64>>,
);

/// A cached figure: `None` = nothing cached, `Some(None)` = cached "not found".
fn cached_count(raw: Option<String>) -> Option<Option<u64>> {
    raw.map(|v| v.parse::<u64>().ok())
}

#[derive(Default)]
struct FeedbackForm {
    generation: u64,
    prompt: Option<bool>,
}

impl FeedbackForm {
    fn open(&mut self, prompt: bool) {
        self.generation += 1;
        self.prompt = Some(prompt);
    }

    fn close(&mut self) -> bool {
        self.prompt.take().unwrap_or(false)
    }

    fn request_id(&self) -> Option<u64> {
        self.prompt.map(|_| self.generation)
    }
}

#[cfg(test)]
#[test]
fn feedback_result_only_matches_the_form_that_submitted_it() {
    let mut form = FeedbackForm::default();
    form.open(false);
    let first = form.request_id();
    assert!(first.is_some());
    assert!(!form.close());
    assert_eq!(form.request_id(), None);

    form.open(true);
    let second = form.request_id();
    assert_ne!(second, first);
    assert!(form.close());
    assert_eq!(form.request_id(), None);
}

fn song_cache_key(video_id: &str) -> String {
    format!("song-stats:flowy:{video_id}")
}

fn flowy_cache_key(channel_id: &str) -> String {
    format!("artist-stats:flowy:{channel_id}")
}

fn vec_model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

fn shelves_model(v: Vec<ShelfVm>) -> ModelRc<Shelf> {
    vec_model(
        v.into_iter()
            .map(|s| Shelf {
                title: super::home::shelf_title(&s.title).into(),
                items: vec_model(s.items),
            })
            .collect(),
    )
}

/// Raflar ekrandakiyle aynı mı (kapak görüntüleri dışında): aynıysa yeniden kurulmaz.
fn same_shelves(shown: &ModelRc<Shelf>, new: &[ShelfVm]) -> bool {
    let bare = |c: &CardItem| CardItem {
        art: Image::default(),
        ..c.clone()
    };
    shown.row_count() == new.len()
        && shown.iter().zip(new).all(|(a, b)| {
            a.title.as_str() == super::home::shelf_title(&b.title)
                && a.items.row_count() == b.items.len()
                && a.items
                    .iter()
                    .zip(&b.items)
                    .all(|(x, y)| bare(&x) == bare(y))
        })
}

/// Modeldeki URL'si eşleşen satırlara görüntüyü yazar.
fn fill<T: Clone + 'static>(
    m: &ModelRc<T>,
    url: &str,
    img: &Image,
    get: impl Fn(&T) -> &SharedString,
    set: impl Fn(&mut T, Image),
) {
    for i in 0..m.row_count() {
        if let Some(mut r) = m.row_data(i)
            && get(&r).as_str() == url
        {
            set(&mut r, img.clone());
            m.set_row_data(i, r);
        }
    }
}

/// Kenar çubuğunda aynı anda tutulacak en çok yüklü kapak. Sanal liste yalnız görünen satırları
/// kurar ama model satırlarındaki görüntüler satır ekrandan çıkınca da kalırdı; sınır aşılınca
/// yeni yüklenen satırdan en uzaktakiler bırakılır (görününce `want-art-sticky` geri ister).
pub(super) const SIDEBAR_ART_KEEP: usize = 96;

/// `loaded`: kapağı yüklü satır sırası. Bırakılacak sıralar: `center`'a en uzak olanlar
/// (`keep` kadarı kalır).
pub(super) fn far_art_rows(loaded: &[usize], center: usize, keep: usize) -> Vec<usize> {
    if loaded.len() <= keep {
        return Vec::new();
    }
    let mut by_distance: Vec<usize> = loaded.to_vec();
    by_distance.sort_by_key(|&i| (i.abs_diff(center), i));
    by_distance.split_off(keep)
}

/// Modeldeki tüm kapakları bırakır (sayfa kapanınca). Satırlar yeniden kurulunca
/// `want-art` ile ArtCache'ten ya da diskten geri gelir.
fn strip<T: Clone + 'static>(m: &ModelRc<T>, has: impl Fn(&T) -> bool, clear: impl Fn(&mut T)) {
    for i in 0..m.row_count() {
        if let Some(mut r) = m.row_data(i)
            && has(&r)
        {
            clear(&mut r);
            m.set_row_data(i, r);
        }
    }
}

fn strip_tracks(m: &ModelRc<TrackRow>) {
    strip(m, |r| r.art.size().width > 0, |r| r.art = Image::default());
}

fn strip_cards(m: &ModelRc<CardItem>) {
    strip(m, |r| r.art.size().width > 0, |r| r.art = Image::default());
}

fn strip_shelves(m: &ModelRc<Shelf>) {
    for i in 0..m.row_count() {
        if let Some(s) = m.row_data(i) {
            strip_cards(&s.items);
        }
    }
}

fn rgb((r, g, b): (u8, u8, u8)) -> slint::Color {
    slint::Color::from_rgb_u8(r, g, b)
}

/// Bugünün yerel tarihi (gün, ay, yıl): "Beğenilenler (12.12.2026)" adı için.
#[cfg(windows)]
pub(super) fn today() -> (u32, u32, i32) {
    let mut t = windows_sys::Win32::Foundation::SYSTEMTIME::default();
    // SAFETY: GetLocalTime yalnız verilen SYSTEMTIME yapısını doldurur; işaretçi geçerli bir
    // yerel değişkeni gösterir.
    unsafe { windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut t) };
    (u32::from(t.wDay), u32::from(t.wMonth), i32::from(t.wYear))
}

/// Arama "Daha fazla göster" için istenebilecek en çok ek sayfa (sağlayıcı da 3 ile sınırlar).
const SEARCH_MORE_PAGES: usize = 3;

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Hesaptan aktarılan kitaplığın sanatçıları (okunamazsa boş; ana sayfa yine kurulur).
fn imported_artists(st: &flowy_store::Store, limit: usize) -> Vec<flowy_store::TopArtist> {
    st.home_library_artists(limit).unwrap_or_else(|e| {
        warn(format!("aktarılan kitaplığın sanatçıları okunamadı: {e:#}"));
        Vec::new()
    })
}

/// Ana sayfanın ham verisini alır: bağlı hesabın rafları ve genel raflar paralel, sonra zevk
/// profilindeki sanatçıların sayfaları (en çok `FETCH_ARTISTS`, `FETCH_CONCURRENCY`
/// eşzamanlı). Yalnız hiçbir şey alınamazsa hata döner.
pub async fn build_home_raw(
    yt: std::sync::Arc<flowy_ytmusic::YtMusic>,
    top: Vec<flowy_store::TopArtist>,
    mut library: Vec<flowy_store::TopArtist>,
    seeds: Vec<SeedArtist>,
    hidden: ArtistSet,
    has_account: bool,
) -> flowy_plugin_api::ProviderResult<HomeRaw> {
    let acc = yt.clone();
    let account = async move {
        if has_account {
            // Oturum hatası `capabilities().library` ile arayüze yansır.
            acc.personal_home().await.unwrap_or_default()
        } else {
            Vec::new()
        }
    };
    // Kutulanır: iç içe istek gelecekleri büyük, meta iş parçacığının yığını küçük.
    let (account, generic) = tokio::join!(Box::pin(account), Box::pin(yt.generic_home_parts()));
    let weight = history_weight(&top, &hidden);
    let lookups = super::home::library_lookups(&library, &hidden, weight);
    for names in lookups.chunks(super::home::FETCH_CONCURRENCY) {
        let mut set = tokio::task::JoinSet::new();
        for name in names.iter().cloned() {
            let yt = yt.clone();
            set.spawn(async move {
                let found = yt.search_artists(&name).await.unwrap_or_default();
                (name, found)
            });
        }
        while let Some(done) = set.join_next().await {
            if let Ok((name, found)) = done {
                super::home::resolve_library_id(&mut library, &name, &found);
            }
        }
    }
    let (taste, _) = taste_artists(&top, &account, &library, &seeds, &hidden);
    let history_artists: Vec<super::home::TasteArtist> = top
        .iter()
        .filter(|t| !hidden.contains(t.id.as_deref(), &t.name))
        .map(|t| super::home::TasteArtist {
            id: t.id.clone(),
            name: t.name.clone(),
        })
        .collect();
    let pages = fetch_artist_pages(fetch_ids(&taste), |id| {
        let yt = yt.clone();
        async move { yt.artist(&id).await }
    })
    .await;
    let feed = personal_feed(&taste, &pages);
    let generic = match generic {
        Ok(g) => g,
        Err(e) if account.is_empty() && pages.is_empty() => return Err(e),
        Err(e) => {
            warn(format!("genel ana sayfa rafları alınamadı: {e}"));
            flowy_ytmusic::GenericHome::default()
        }
    };
    Ok(HomeRaw {
        account,
        taste,
        feed,
        new_albums: generic.new_albums,
        charts: generic.charts,
        seeds,
        popular: generic.popular,
        popular_title: generic.popular_title,
        history_weight: weight,
        history_artists,
        has_library: !library.is_empty(),
    })
}

/// Bugünün tarihi (gün, ay, yıl). Windows dışında saat dilimi bilgisi olmadan UTC kullanılır.
#[cfg(target_os = "linux")]
pub(crate) fn today() -> (u32, u32, i32) {
    // SAFETY: localtime_r yalnız bu çağrının yerel zaman ve tm alanlarını kullanır.
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut result = std::mem::MaybeUninit::uninit();
        if libc::localtime_r(&now, result.as_mut_ptr()).is_null() {
            return (1, 1, 1970);
        }
        let tm = result.assume_init();
        (tm.tm_mday as u32, (tm.tm_mon + 1) as u32, tm.tm_year + 1900)
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
pub(super) fn today() -> (u32, u32, i32) {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    // Howard Hinnant'ın civil_from_days algoritması.
    let z = secs.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = (yoe + era * 400 + i64::from(m <= 2)) as i32;
    (d, m, y)
}

/// İlk kurulum hesabın durumunu bekliyorsa artık başlayabileceğini bildirir. Sayfa denetleyicisi
/// bu sırada ödünçte olduğundan çağrı sıradaki turda yapılır.
fn open_waiting_setup(ui: &AppWindow) {
    if ui.global::<crate::SetupState>().get_waiting() {
        let weak = ui.as_weak();
        slint::Timer::single_shot(Duration::ZERO, move || {
            if let Some(ui) = weak.upgrade() {
                ui.global::<crate::SetupState>().invoke_ready();
            }
        });
    }
}

/// Aramadan açılan öğenin kartı; kapağı satır görününce istenir.
/// Aynı adresli kartın yüklenmiş görseli yeni modele taşınır.
fn keep_art(new: &mut [CardItem], old: &slint::ModelRc<CardItem>) {
    for card in new {
        if let Some(o) = old
            .iter()
            .find(|o| o.art_url == card.art_url && o.art.size().width > 0)
        {
            card.art = o.art;
        }
    }
}

fn opened_card(o: flowy_store::OpenedSearch) -> CardItem {
    CardItem {
        round: o.kind == "artist",
        kind: o.kind.into(),
        id: o.id.into(),
        title: super::ui_text(&o.title),
        subtitle: super::ui_text(&o.subtitle),
        art_url: o.art_url.into(),
        ..Default::default()
    }
}

impl PagesCtl {
    pub fn install(
        ui: &AppWindow,
        store_tx: Sender<StoreJob>,
        images_dir: PathBuf,
        art_cache_bytes: usize,
        counter_enabled: bool,
    ) {
        ui.global::<SettingsState>().set_counter(counter_enabled);
        counter::set_allowed(counter_enabled);
        let images_dir_parent = images_dir.parent().map(Path::to_path_buf);
        let ctl = Self::new(ui.as_weak(), store_tx.clone(), images_dir, art_cache_bytes);
        PAGES.with(|p| *p.borrow_mut() = Some(Rc::new(RefCell::new(ctl))));
        wire(ui);
        ui.global::<NowState>().on_lyric_slice(lyric_slice);
        ui.global::<NowState>().on_lyric_prefix(lyric_prefix);
        super::import::install(ui);
        if let Some(data) = &images_dir_parent {
            super::local_music::install(ui, &store_tx, data);
            super::devices::install(ui, &store_tx, data);
        }
        crate::connections::install(ui, &store_tx);
        crate::handoff::install(ui);
        crate::lyric_card::install(ui);
        crate::card_sheet::install(ui, &store_tx);
        super::account_library::install(ui, store_tx, images_dir_parent.as_deref());
        statistics::install(ui);
        crate::year_story::install(ui);
        with_pages(|p| {
            p.load_liked();
            p.refresh_local_missing();
            p.load_personal();
            p.load_downloads();
            p.load_settings();
            p.route_changed();
            p.start_prompt_timer();
            p.start_follow_timer();
        });
    }

    fn new(
        ui: slint::Weak<AppWindow>,
        store_tx: Sender<StoreJob>,
        images_dir: PathBuf,
        art_cache_bytes: usize,
    ) -> Self {
        Self {
            ui,
            meta: None,
            automatic: Default::default(),
            panel: Default::default(),
            reading: Default::default(),
            pending_song_link: None,
            song_link_revision: 0,
            pinned_search_track: None,
            meta_failed: false,
            core_retry: None,
            handle: None,
            store_tx,
            blocked_tracks: Vec::new(),
            statistics: statistics::Statistics::default(),
            images_dir,
            data_dir: None,
            offline_cache: None,
            offline_seq: 0,
            thumbs: None,
            art: ArtCache::new(art_cache_bytes),
            pending: HashSet::new(),
            art_batch: Vec::new(),
            art_timer_armed: false,
            game_quiet: false,
            beat_quiet: std::cell::Cell::new(None),
            lists: HashMap::new(),
            account_rows: None,
            add: Default::default(),
            edit: Default::default(),
            card_tracks: HashMap::new(),
            palette_targets: Vec::new(),
            liked: HashSet::new(),
            liked_mirror: Arc::default(),
            liked_sync: Default::default(),
            route: (Page::Home, String::new()),
            route_gen: 0,
            visit_gen: u64::MAX,
            page_gen: 0,
            detail_shown: None,
            account_detail: false,
            offline_shown: None,
            search_gen: 0,
            search_more_pages: 0,
            search_shown: 0,
            search_own_shown: 0,
            search_failed: false,
            search_waits_for_meta: false,
            search_net_back: 0,
            palette_waits_for_meta: false,
            search_early_shown: 0,
            search_tab: 0,
            palette_query: String::new(),
            suggest_gen: 0,
            palette_gen: 0,
            search_timer: slint::Timer::default(),
            palette_timer: slint::Timer::default(),
            restart_timer: slint::Timer::default(),
            restart_gate: crate::restart::RestartGate::new(false),
            restart_clock: std::time::Instant::now(),
            home_loaded: None,
            home_loading: false,
            home_raw: None,
            home_account_gen: 0,
            home_reload_after: false,
            home_recent: Vec::new(),
            home_hidden: Vec::new(),
            home_show_generic: false,
            home_dirty: false,
            home_pref_gen: 0,
            home_refetch: false,
            home_failed_at: None,
            home_picker: false,
            home_picker_account: false,
            home_card_artists: HashMap::new(),
            seed_results: Vec::new(),
            seed_picked: Vec::new(),
            seed_gen: 0,
            seed_timer: slint::Timer::default(),
            home_recent_keys: Vec::new(),
            detail_cache: VecDeque::new(),
            artist_stats: ArtistStatsVm::default(),
            detail_art_url: String::new(),
            detail_art_req: Default::default(),
            phone_art: cfg!(target_os = "android"),
            home_smart: Vec::new(),
            detail_source: None,
            detail_recency: HashMap::new(),
            detail_added: Vec::new(),
            now_source: None,
            now_state: PlaybackState::Stopped,
            batch: std::cell::RefCell::new(None),
            detail_pin: None,
            detail_meta: None,
            local_view: None,
            local_lib: None,
            lan_dl: HashMap::new(),
            local_missing: HashSet::new(),
            local_search_gen: 0,
            resume_track: None,
            playlist_selection: Selection::default(),
            multi_selection: Selection::default(),
            multi_list: String::new(),
            detail_sort: PlaylistSort::default(),
            unsorted_detail: None,
            lan_view: None,
            #[cfg(test)]
            test_lan: None,
            detail_waiting: false,
            detail_net_down: false,
            detail_net_done: 0,
            menu: None,
            menu_gen: 0,
            menu_subs: Vec::new(),
            save: save_ctl::SaveState::default(),
            enrich: enrich_ctl::EnrichSlot::default(),
            dialog: None,
            prompt_timer: slint::Timer::default(),
            session_start: std::time::Instant::now(),
            feedback_form: FeedbackForm::default(),
            counter_private: false,
            now_stats_gen: 0,
            now_mine: None,
            prompt_job: false,
            crash_pending: Vec::new(),
            crash_pref: crate::reports::CrashPref::default(),
            lib_folder: None,
            personal: HashMap::new(),
            tag_counts: Vec::new(),
            tag_filter: Vec::new(),
            lib_folder_parent: None,
            now_track: None,
            now_key: String::new(),
            now_art_url: String::new(),
            now_art_fallback: None,
            lyrics: LyricsTracker::default(),
            lyric_lines: Vec::new(),
            lyric_index: -1,
            lyric_offset: 0,
            lyric_offset_ready: false,
            lyric_track_gen: 0,
            lyric_position: 0,
            dl: DlState::default(),
            chords: ChordsPanel::default(),
            chords_published_index: -2,
            chords_strip_page: 0,
            drag: None,
            artist: Default::default(),
        }
    }

    pub(super) fn ui(&self) -> Option<AppWindow> {
        self.ui.upgrade()
    }

    fn store(&self, job: impl FnOnce(&Store) + Send + 'static) {
        let _ = self.store_tx.send(Box::new(job));
    }

    // --- Oyun modu (system/game.rs çağırır; kayıtlı tercihler değişmez) ---

    /// Etkin hareket seviyesini yeniden hesaplar (oyun modu `game::ui_quiet()` ile 0 yapar).
    pub fn game_motion(&self) {
        let Some(ui) = self.ui() else { return };
        let s = ui.global::<SettingsState>();
        let stored = s.get_motion_level().clamp(0, 3) as u8;
        apply_motion(&ui, stored, s.get_motion_system());
    }

    /// Söz vurgusu gibi konuma bağlı yeniden çizimleri durdurur / son konumu uygular.
    pub fn game_quiet(&mut self, on: bool) {
        self.game_quiet = on;
        if on {
            // Süren akor çözümlemesi oyun boyunca durur (hazır sonuç korunur).
            if matches!(self.chords.phase, Phase::Analyzing(_)) {
                self.request_chords();
            }
        } else {
            self.sync_lyric_position();
            if self.chords.phase == Phase::GameMode {
                self.request_chords();
            } else {
                self.sync_chords_position();
            }
            // Oyun sırasında başlayan şarkının dalgası şimdi hesaplanabilir.
            self.sync_peaks();
        }
    }

    /// Tells the core whether beats may be measured now: not in game mode, on battery saver or
    /// with the power-saving preset. Independent of the beat-matching setting, so a setting
    /// read from a file never finds a stale answer.
    pub(crate) fn refresh_beat_quiet(&self) {
        let quiet =
            crate::game::engaged() || self.chords_battery_saver() || crate::power::battery_saver();
        if self.beat_quiet.replace(Some(quiet)) != Some(quiet) {
            self.send_quiet(AppCommand::SetBeatQuiet(quiet));
        }
    }

    /// Ön yüklemeyi etkin değerle (oyunda en çok "yalnız adres") yeniden gönderir.
    pub fn game_preload(&self) {
        self.refresh_beat_quiet();
        let Some(ui) = self.ui() else { return };
        self.send_quiet(AppCommand::SetPreload(
            perf_from_ui(&ui).effective_preload_mode(crate::game::engaged()),
        ));
    }

    /// İndirmeleri bekletir / sürdürür (kullanıcının duraklattıkları değişmez).
    pub fn game_hold_downloads(&self, on: bool) {
        self.send_quiet(AppCommand::HoldDownloads(on));
    }

    /// Arayüzdeki küçük resim önbelleğini bırakır. Görünür satırlar kendi görsellerini tutar;
    /// sonraki istekler diskten tembelce dolar. Bırakılan bayt.
    pub fn drop_art_cache(&mut self) -> usize {
        let freed = self.art.bytes;
        self.art.map.clear();
        self.art.map.shrink_to_fit();
        self.art.order.clear();
        self.art.order.shrink_to_fit();
        self.art.bytes = 0;
        freed
    }

    /// Oyun modu ayarlarını arayüze yazar.
    pub fn show_game_config(&self, cfg: &crate::game::Config) {
        let Some(ui) = self.ui() else { return };
        let s = ui.global::<SettingsState>();
        s.set_game_mode(cfg.mode.index());
        s.set_game_pause_downloads(cfg.pause_downloads);
        let list =
            |v: &[String]| vec_model(v.iter().map(|x| SharedString::from(x.as_str())).collect());
        s.set_game_list(list(&cfg.games));
        s.set_game_exclude(list(&cfg.excluded));
    }

    /// Canlı durum satırı ("Şu an: VALORANT algılandı" / "Oyun algılanmadı").
    pub fn set_game_status(&self, text: &str) {
        if let Some(ui) = self.ui() {
            ui.global::<SettingsState>().set_game_status(text.into());
        }
    }

    /// Ayarı değiştirir, kaydeder ve arayüzü günceller; algılayıcı ayrıca haber alır.
    fn change_game_config(&mut self, f: impl FnOnce(&mut crate::game::Config)) {
        let before = crate::game::config();
        let cfg = crate::game::update_config(f);
        use crate::game::keys as gk;
        if cfg.mode != before.mode {
            self.persist(gk::MODE, cfg.mode.as_str().to_string());
        }
        if cfg.pause_downloads != before.pause_downloads {
            self.persist(gk::PAUSE_DOWNLOADS, cfg.pause_downloads);
        }
        if cfg.games != before.games {
            self.persist(gk::LIST, cfg.games.clone());
        }
        if cfg.excluded != before.excluded {
            self.persist(gk::EXCLUDE, cfg.excluded.clone());
        }
        self.show_game_config(&cfg);
    }

    /// Exe seçtirir ve oyun listesine (`exclude` ise hariç tutulanlara) ekler.
    fn pick_game_exe(&self, exclude: bool) {
        let Some(ui) = self.ui() else { return };
        let title = if exclude {
            t("Hariç tutulacak programı seç")
        } else {
            t("Oyunu seç")
        };
        let started = crate::window::pick_exe(ui.window(), title, move |path| {
            let Some(path) = path else { return };
            let name = crate::game::exe_name(&path.to_string_lossy());
            if !name.to_ascii_lowercase().ends_with(".exe") {
                toast(t("Yalnız .exe dosyası eklenebilir"));
                return;
            }
            post_pages(move |p| {
                p.change_game_config(|c| {
                    let list = if exclude {
                        &mut c.excluded
                    } else {
                        &mut c.games
                    };
                    crate::game::list_add(list, &name);
                })
            });
        });
        if !started {
            toast(t("Dosya seçici açılamadı"));
        }
    }

    /// Çekirdek henüz yoksa sessizce atlar (ayar açılışta yeniden gönderilir).
    fn send_quiet(&self, cmd: AppCommand) {
        if let Some(h) = &self.handle {
            h.send(cmd);
        }
    }

    fn send(&self, cmd: AppCommand) {
        self.try_send(cmd);
    }

    fn try_send(&self, cmd: AppCommand) -> bool {
        if crate::listen_together::guest_blocks(&cmd) {
            return false;
        }
        let Some(handle) = &self.handle else {
            toast(t("Oynatıcı henüz hazır değil"));
            return false;
        };
        handle.try_send(cmd)
    }

    /// Ağ istemcisi (liste aktarma kullanır); henüz kurulmadıysa `None`.
    pub fn meta(&self) -> Option<Meta> {
        if self.meta.is_none() {
            // Hiç kurulamadıysa yeniden dener (sonuç `set_meta` ile gelir).
            self.core_retry_soon();
        }
        self.meta.clone()
    }

    pub(crate) fn listen_together_meta(&self) -> Option<Meta> {
        self.handle.as_ref().and(self.meta.as_ref()).cloned()
    }

    fn core_retry_soon(&self) {
        if self.meta_failed {
            slint::Timer::single_shot(Duration::ZERO, || {
                with_pages(|p| {
                    p.retry_core();
                })
            });
        }
    }

    /// Veritabanı iş parçacığında iş çalıştırır.
    pub fn store_job(&self, job: impl FnOnce(&Store) + Send + 'static) {
        self.store(job);
    }

    /// Aktarma önizlemesi: ilk önizlemede kuyruk saklanır, önizleme istatistiğe sayılmaz.
    pub fn preview_track(&self, t: Track) {
        self.send(AppCommand::Preview(t));
    }

    /// Önizlemeyi duraklatır ya da sürdürür.
    pub fn toggle_preview_play(&self) {
        self.send(AppCommand::TogglePlay);
    }

    /// Önizleme bitti: saklanan kuyruk kaldığı yerde, duraklatılmış döner.
    pub fn end_preview(&self) {
        if let Some(h) = &self.handle {
            h.send(AppCommand::EndPreview);
        }
    }

    /// Aktarılan liste oluşturuldu: kütüphane ve kenar çubuğu yenilenir, listeye gidilir.
    pub fn open_created_playlist(&mut self, id: i64, name: &str, n: usize) {
        self.reload_library_and_sidebar();
        if let Some(ui) = self.ui()
            && ui.global::<crate::SetupState>().get_active()
        {
            ui.global::<crate::SetupState>().set_imported(true);
        } else {
            self.navigate(Page::Playlist, &local_route(id));
        }
        toast_owned(tf(
            "“{name}” listesi oluşturuldu ({n} şarkı)",
            &[("name", &name), ("n", &n)],
        ));
    }

    pub fn set_meta(&mut self, meta: Meta) {
        if let Some(ui) = self.ui() {
            super::account_library::set_caps(&ui, meta.yt.capabilities());
            open_waiting_setup(&ui);
        }
        self.meta = Some(meta);
        self.sync_automatic();
        // Takip edilen başka kaynaklı listeler (YouTube Music, bağlı bilgisayar) ağ hazır
        // olunca bir kez okunur; sonrası zamanlayıcı ve değişiklik olaylarıyla.
        self.sync_followed_lists(dl_ctl::FollowSync::All);
        // Ağ hazır olmadan açılmış sayfa varsa şimdi yükle.
        self.route_changed();
        self.artist_core_settled();
        self.load_song_link();
        self.repeat_waiting_search();
    }

    /// Arka uç kurulamadı (main.rs). Açık sayfa hata durumuna geçer.
    pub fn set_meta_failed(&mut self) {
        self.meta_failed = true;
        self.route_changed();
        self.artist_core_settled();
        // Kurulum ağsız da geçilebilir: sağlayıcı kurulamadı diye beklemede kalmaz.
        if let Some(ui) = self.ui() {
            open_waiting_setup(&ui);
        }
    }

    /// Android: çekirdek (ses motoru ya da iş parçacığı) kurulamadı; ağ istemcisi önceden bağlanmış
    /// olabilir, bu yüzden "Yeniden dene" yolunun açılması için unutulur.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub fn set_core_failed(&mut self) {
        self.meta = None;
        self.set_meta_failed();
    }

    pub fn set_core_retry(&mut self, f: std::rc::Rc<dyn Fn()>) {
        self.core_retry = Some(f);
    }

    /// Ağ istemcisi hiç kurulamadıysa "Yeniden dene" arka ucu yeniden kurar.
    /// Döndürülen `true`, yeniden kurulumun başladığını söyler (sonuç `set_meta` ile gelir).
    fn retry_core(&mut self) -> bool {
        if self.meta.is_some() || !self.meta_failed {
            return false;
        }
        let Some(f) = self.core_retry.clone() else {
            return false;
        };
        self.meta_failed = false;
        if let Some(ui) = self.ui() {
            ui.global::<HomeState>().set_status(0);
            ui.global::<DetailState>().set_status(0);
        }
        self.detail_waiting = true;
        self.artist_core_retry();
        f();
        true
    }

    pub fn set_handle(&mut self, h: ControllerHandle) {
        crate::lan_live::set_handle(h.clone());
        if crate::game::downloads_held() {
            h.send(AppCommand::HoldDownloads(true));
        }
        if let Some(ui) = self.ui() {
            h.send(AppCommand::SetPreload(
                perf_from_ui(&ui).effective_preload_mode(crate::game::engaged()),
            ));
        }
        self.handle = Some(h);
        // The core measures no beat until it has been told how things stand.
        self.beat_quiet.set(None);
        self.refresh_beat_quiet();
    }

    fn cancel_song_link(&mut self) {
        self.song_link_revision = self.song_link_revision.wrapping_add(1);
        self.pending_song_link = None;
    }

    fn song_link_token(&self) -> SongLinkToken {
        SongLinkToken {
            revision: self.song_link_revision,
            route_gen: self.route_gen,
            search_gen: self.search_gen,
            suggest_gen: self.suggest_gen,
        }
    }

    fn song_link_valid(&self, token: SongLinkToken) -> bool {
        self.route.0 == Page::Search && self.song_link_token() == token
    }

    /// `flowy://` bağlantısı. Katılma daveti (`katil`) Discord'daki "Katıl" ile aynı yoldan,
    /// aynı izin ve gizlilik denetimleriyle işlenir. Diğer bağlantılar çalmayı başlatmaz, kuyruğu
    /// değiştirmez ve birlikte dinlemeden çıkarmaz: şarkı bağlantısı, şarkıyı ilk satır olarak Arama
    /// sayfasında açar ve satıra odaklanır; çalmayı kullanıcı başlatır.
    pub fn open_deep_link(&mut self, link: flowy_integrations::deep_link::DeepLink) {
        use flowy_integrations::deep_link::Kind;
        self.cancel_song_link();
        self.pinned_search_track = None;
        match link.kind {
            Kind::Artist => self.navigate(Page::Artist, &link.id),
            Kind::Album => self.navigate(Page::Album, &link.id),
            Kind::Playlist => self.navigate(Page::Playlist, &link.id),
            Kind::Join => {
                if !crate::listen_together::submit_link_join(&link.id) {
                    toast("Birlikte dinleme bağlantısı geçersiz");
                }
            }
            Kind::Song => {
                self.navigate(Page::Search, "");
                self.pending_song_link = Some(link.id);
                self.load_song_link();
            }
        }
    }

    fn load_song_link(&mut self) {
        let Some(meta) = self.meta.clone() else {
            return;
        };
        if self.route.0 != Page::Search {
            return;
        }
        let Some(id) = self.pending_song_link.take() else {
            return;
        };
        let token = self.song_link_token();
        let yt = meta.yt.clone();
        meta.spawn(async move {
            let track = crate::meta::guarded(async move { yt.track_by_video_id(&id).await }).await;
            post_pages(move |p| {
                if !p.song_link_valid(token) {
                    return;
                }
                match track {
                    Ok(track) => p.show_linked_song(track),
                    Err(_) => toast("Bağlantıdaki şarkı açılamadı"),
                }
            });
        });
    }

    /// Çözülen şarkıyı hemen ilk satır yapar (çalmaz). Ardından metin araması zengin kaydı getirirse
    /// o kayıt bu satırın yerine geçer; arama hata verirse ya da sorgu boşsa şarkı görünmeye devam eder.
    fn show_linked_song(&mut self, track: Track) {
        let query = linked_song_query(&track);
        self.search_submit(query.clone().into());
        self.pinned_search_track = Some((self.search_gen, track.clone()));
        self.show_search_results(
            flowy_plugin_api::SearchResults {
                tracks: vec![track],
                albums: Vec::new(),
                artists: Vec::new(),
                playlists: Vec::new(),
            },
            TopKind::Song,
            true,
        );
    }

    /// Arama sonuçlarını (ya da tek bir çözülen şarkıyı) arayüze basar.
    fn show_search_results(
        &mut self,
        r: flowy_plugin_api::SearchResults,
        top: TopKind,
        focus_first: bool,
    ) {
        let Some(ui) = self.ui() else { return };
        let s = ui.global::<SearchState>();
        let mut tabs = search_tabs(&r, |t| self.is_hearted(&track_key(t)));
        self.decorate_rows(&mut tabs.tracks);
        self.mark_unavailable(&mut tabs.tracks, &r.tracks);
        self.multi_selection.clear();
        self.publish_multi_selection();
        self.lists.insert("search", r.tracks);
        s.set_tab_counts(vec_model(tabs.counts().iter().map(|&n| n as i32).collect()));
        let tab = if focus_first || ui.global::<crate::Phone>().get_active() {
            tabs.first_tab()
        } else {
            5
        };
        // Aynı aramanın sonuçları yenilenirken kullanıcının açtığı sekme kalır.
        let gen_ = self.search_gen;
        let again = self.search_own_shown == gen_ || self.search_early_shown == gen_;
        if !again || s.get_tab() == self.search_tab {
            s.set_tab(tab);
            self.search_tab = tab;
        }
        s.set_status(if tabs.is_empty() { 3 } else { 2 });
        self.set_search_top(&s, top);
        self.search_more_pages = 0;
        s.set_more_status(if tabs.tracks.is_empty() { 0 } else { 1 });
        s.set_has_album(tabs.tracks.iter().any(|t| !t.album.is_empty()));
        s.set_tracks(vec_model(tabs.tracks));
        s.set_artists(vec_model(tabs.artists));
        s.set_albums(vec_model(tabs.albums));
        s.set_playlists(vec_model(tabs.playlists));
        self.adopt_local_results();
        if focus_first {
            // Bağlantıdaki şarkı ilk satırda; satıra odaklan (çalmak için Enter/tıklama).
            ui.global::<crate::Pages>()
                .invoke_request_focus("search".into(), 0);
        }
    }

    pub fn set_data_dir(&mut self, dir: PathBuf) {
        if let Some(ui) = self.ui() {
            ui.global::<SettingsState>()
                .set_data_dir(dir.display().to_string().into());
            let generation = crate::sinema_background::begin_operation();
            let weak = ui.as_weak();
            let restore_dir = dir.clone();
            if std::thread::Builder::new()
                .name("flowy-sinema-background".into())
                .spawn(move || {
                    let result = crate::sinema_background::restore(&restore_dir, generation);
                    let _ = weak.upgrade_in_event_loop(move |ui| {
                        if !crate::sinema_background::is_current(generation) {
                            return;
                        }
                        match result {
                            Ok(Some(pixels)) => ui
                                .global::<crate::Sinema>()
                                .set_user_background(slint::Image::from_rgba8(pixels)),
                            Ok(None) => {}
                            Err(error) => {
                                with_shell(|shell| shell.show_toast(error.message()));
                            }
                        }
                    });
                })
                .is_err()
            {
                crate::warn("Sinema arka planı yükleme iş parçacığı başlatılamadı");
            }
        }
        self.data_dir = Some(dir);
    }

    fn pick_sinema_background(&self) {
        let (Some(ui), Some(data_dir)) = (self.ui(), self.data_dir.clone()) else {
            toast(t("Dosya seçici açılamadı."));
            return;
        };
        let weak = ui.as_weak();
        let started = crate::window::pick_file(
            ui.window(),
            t("Arka plan görseli seç"),
            t("Görseller"),
            "*.png;*.jpg;*.jpeg;*.webp;*.gif",
            {
                let picker_weak = weak.clone();
                move |selected| {
                    let Some(source) = selected else { return };
                    let generation = crate::sinema_background::begin_operation();
                    let worker_weak = picker_weak.clone();
                    if std::thread::Builder::new()
                        .name("flowy-sinema-background".into())
                        .spawn(move || {
                            let result = crate::sinema_background::store_selected(
                                &source, &data_dir, generation,
                            );
                            let _ = worker_weak.upgrade_in_event_loop(move |ui| {
                                if !crate::sinema_background::is_current(generation) {
                                    return;
                                }
                                match result {
                                    Ok(Some(pixels)) => ui
                                        .global::<crate::Sinema>()
                                        .set_user_background(slint::Image::from_rgba8(pixels)),
                                    Ok(None) => {}
                                    Err(error) => {
                                        with_shell(|shell| shell.show_toast(error.message()));
                                    }
                                }
                            });
                        })
                        .is_err()
                    {
                        let _ = picker_weak.upgrade_in_event_loop(move |_| {
                            with_shell(|shell| {
                                shell.show_toast(
                                    crate::sinema_background::BackgroundError::Io.message(),
                                )
                            });
                        });
                    }
                }
            },
        );
        if !started {
            toast(t("Dosya seçici açılamadı."));
        }
    }

    fn remove_sinema_background(&self) {
        let (Some(ui), Some(data_dir)) = (self.ui(), self.data_dir.clone()) else {
            return;
        };
        let generation = crate::sinema_background::begin_operation();
        let weak = ui.as_weak();
        if std::thread::Builder::new()
            .name("flowy-sinema-background".into())
            .spawn(move || {
                let result = crate::sinema_background::remove(&data_dir, generation);
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    if !crate::sinema_background::is_current(generation) {
                        return;
                    }
                    match result {
                        Ok(true) => ui
                            .global::<crate::Sinema>()
                            .set_user_background(slint::Image::default()),
                        Ok(false) => {}
                        Err(error) => {
                            with_shell(|shell| shell.show_toast(error.message()));
                        }
                    }
                });
            })
            .is_err()
        {
            toast(crate::sinema_background::BackgroundError::Io.message());
        }
    }

    pub fn set_offline_cache(&mut self, cache: Option<Arc<flowy_core::MediaCache>>) {
        self.offline_cache = cache;
    }

    pub fn set_thumbs(&mut self, t: ThumbLoader) {
        self.thumbs = Some(t);
    }

    // --- Küçük resimler ---

    fn want_art(&mut self, url: SharedString, px: i32, sticky: bool) {
        if url.is_empty() || px <= 0 {
            return;
        }
        self.art_batch.push(((url.to_string(), px as u32), sticky));
        // Satır kurulurken model değiştirilmesin: bir sonraki turda topluca işlenir.
        if !self.art_timer_armed {
            self.art_timer_armed = true;
            slint::Timer::single_shot(Duration::ZERO, || with_pages(|p| p.flush_art()));
        }
    }

    fn flush_art(&mut self) {
        self.art_timer_armed = false;
        if let (Some(t), Some(ui)) = (&self.thumbs, self.ui()) {
            t.set_scale(ui.window().scale_factor());
        }
        for (k, sticky) in std::mem::take(&mut self.art_batch) {
            if let Some(img) = self.art.get(&k) {
                self.apply_art(&k.0, k.1, &img, None);
            } else if self.pending.len() < crate::images::THUMB_QUEUE
                && !self.pending.contains(&k)
                && let Some(t) = &self.thumbs
            {
                let sent = if sticky {
                    t.request_sticky(&k.0, k.1)
                } else {
                    let online = !self.handle.as_ref().is_some_and(|h| h.known_offline());
                    t.request_with_network(&k.0, k.1, online)
                };
                if sent {
                    self.pending.insert(k);
                }
            }
        }
    }

    pub fn on_thumb(&mut self, res: crate::images::ThumbResult) {
        let k = (res.url, res.px);
        self.pending.remove(&k);
        // Geç gelen eski sayfa görseli de burada biter. Telefon kartı (512) bunun altındadır.
        if k.1 >= NOW_ART_PX {
            // Tek büyük görsel: ArtCache'e girmez (küçük resimleri taşırmasın).
            if k == self.detail_art_req {
                match &res.buffer {
                    Some(buf) => self.show_detail_art(Image::from_rgba8(buf.clone()), res.accent),
                    None => {
                        // Büyüğü alınamadı (çevrimdışı): her zamanki boy denenir. Kare resim geniş
                        // sanatçı başlığına gerilmez, yuvarlak resme düşülür.
                        if let Some(ui) = self.ui() {
                            let disco = ui.global::<crate::DiscoState>();
                            if disco.get_hero() {
                                // Önceki geniş görsel de yuvarlak resim yerine konmaz.
                                ui.global::<DetailState>().set_has_art(false);
                            }
                            disco.set_hero(false);
                        }
                        self.detail_art_req = (self.detail_art_url.clone(), LARGE_ART_PX);
                        self.request_detail_art();
                    }
                }
            }
            if k.0 != self.now_art_url {
                return;
            }
            match res.buffer {
                Some(buf) => {
                    if let Some(ui) = self.ui() {
                        let n = ui.global::<NowState>();
                        n.set_art(Image::from_rgba8(buf));
                        n.set_has_art(true);
                    }
                }
                None => {
                    if let Some(next) = self.now_art_fallback.take() {
                        self.now_art_url = next.clone();
                        self.queue_now_art(&next, 3);
                    }
                }
            }
            return;
        }
        let Some(buf) = res.buffer else { return };
        let img = Image::from_rgba8(buf);
        if !res.fallback {
            self.art.put(k.clone(), img.clone());
        }
        self.apply_art(&k.0, k.1, &img, res.accent);
    }

    fn show_detail_art(&self, img: Image, accent: Option<(u8, u8, u8)>) {
        let Some(ui) = self.ui() else { return };
        let d = ui.global::<DetailState>();
        d.set_art(img);
        d.set_has_art(true);
        if let Some(a) = accent {
            d.set_tint(rgb(a));
        }
    }

    fn request_detail_art(&mut self) {
        let k = self.detail_art_req.clone();
        if let Some(img) = self.art.get(&k) {
            self.show_detail_art(img, None);
        } else if let Some(t) = &self.thumbs {
            t.request(&k.0, k.1);
        }
    }

    fn apply_art(&mut self, url: &str, px: u32, img: &Image, accent: Option<(u8, u8, u8)>) {
        let Some(ui) = self.ui() else { return };
        self.apply_panel_art(&ui, url, px, img);
        if px == LARGE_ART_PX {
            if self.detail_art_req == (url.to_string(), px) {
                self.show_detail_art(img.clone(), accent);
            }
            return;
        }
        let tr = |m: ModelRc<TrackRow>| fill(&m, url, img, |r| &r.art_url, |r, i| r.art = i);
        let cards = |m: ModelRc<CardItem>| fill(&m, url, img, |r| &r.art_url, |r, i| r.art = i);
        let shelves = |m: ModelRc<Shelf>| {
            for i in 0..m.row_count() {
                if let Some(s) = m.row_data(i) {
                    cards(s.items);
                }
            }
        };
        // Aynı adres hem satırda (72) hem kartta (160) olabilir; sonuç yalnız kendi boyutunu
        // isteyen modellere gider (hafif modda satır sonucu kare kırpılmış ve küçüktür).
        if px == card_art_px() || px == 512 {
            self.artist_card_art(&ui, url, img);
            let home = ui.global::<HomeState>();
            for seeds in [home.get_seed_results(), home.get_seed_picked()] {
                fill(&seeds, url, img, |s| &s.art_url, |s, i| s.art = i);
            }
            let s = ui.global::<SearchState>();
            cards(s.get_artists());
            cards(s.get_albums());
            cards(s.get_playlists());
            cards(s.get_opened());
            shelves(ui.global::<DetailState>().get_shelves());
            shelves(ui.global::<HomeState>().get_shelves());
            cards(ui.global::<LibraryState>().get_items());
            return;
        }
        tr(ui.global::<SearchState>().get_tracks());
        tr(ui.global::<AppState>().get_queue_recent());
        tr(ui.global::<DetailState>().get_tracks());
        tr(ui.global::<crate::DiscoState>().get_liked_tracks());
        tr(ui.global::<LibraryState>().get_offline_tracks());
        fill(
            &ui.global::<crate::SaveSheet>().get_rows(),
            url,
            img,
            |r: &crate::SaveRow| &r.art_url,
            |r, i| r.art = i,
        );
        fill(
            &ui.global::<crate::AddSheet>().get_rows(),
            url,
            img,
            |r: &crate::AddRow| &r.art_url,
            |r, i| r.art = i,
        );
        dl_ctl::fill_download_art(&ui, url, img);
        fill(
            &ui.global::<PaletteState>().get_items(),
            url,
            img,
            |r: &PaletteItem| &r.art_url,
            |r, i| r.art = i,
        );
        // Kenar çubuğu kapakları (sabitlenenler ve listeler).
        let side = |m: ModelRc<crate::SidebarItem>| {
            fill(&m, url, img, |r| &r.art_url, |r, i| r.art = i);
            let mut loaded = Vec::new();
            let mut center = None;
            for i in 0..m.row_count() {
                if let Some(r) = m.row_data(i) {
                    if r.art.size().width > 0 {
                        loaded.push(i);
                    }
                    if center.is_none() && r.art_url.as_str() == url {
                        center = Some(i);
                    }
                }
            }
            for i in far_art_rows(&loaded, center.unwrap_or(0), SIDEBAR_ART_KEEP) {
                if let Some(mut r) = m.row_data(i) {
                    r.art = Image::default();
                    m.set_row_data(i, r);
                }
            }
        };
        side(ui.global::<AppState>().get_library());
        fill(
            &ui.global::<AppState>().get_queue(),
            url,
            img,
            |r: &crate::QueueItem| &r.art_url,
            |r, i| r.art = i,
        );
        super::import::apply_art(&ui, url, img);
        statistics::apply_art(&ui, url, img);
    }

    /// Kapanan sayfanın modellerindeki kapakları bırakır: modeller globaldir ve sayfa
    /// bileşeni yok edilse de içlerindeki görüntüler bellekte kalırdı.
    fn strip_page_art(&mut self, page: Page) {
        let Some(ui) = self.ui() else { return };
        match page {
            Page::Home => strip_shelves(&ui.global::<HomeState>().get_shelves()),
            Page::Search => {
                let s = ui.global::<SearchState>();
                strip_tracks(&s.get_tracks());
                strip_cards(&s.get_artists());
                strip_cards(&s.get_albums());
                strip_cards(&s.get_playlists());
                strip_cards(&s.get_opened());
            }
            Page::Library => {
                strip_cards(&ui.global::<LibraryState>().get_items());
                dl_ctl::strip_download_art(&ui);
            }
            Page::Album | Page::Artist | Page::Playlist => {
                let d = ui.global::<DetailState>();
                strip_tracks(&d.get_tracks());
                strip_shelves(&d.get_shelves());
                self.artist_strip_art(&ui);
                d.set_art(Image::default());
                d.set_has_art(false);
            }
            Page::Statistics => statistics::strip_art(&ui),
            Page::NowPlaying => {
                if self.phone_now_open() {
                    return;
                }
                // 800 px kapak (~2,5 MB) sayfa kapanınca bırakılır; dönünce yeniden istenir.
                let n = ui.global::<NowState>();
                n.set_art(Image::default());
                n.set_has_art(false);
                self.now_art_url.clear();
                self.now_art_fallback = None;
            }
            _ => {}
        }
    }

    /// Eski sayfanın kapaklarını bırakır. Sayfa yuvası solarken (160 ms) bileşenleri hâlâ
    /// yaşar; o sırada bırakılırsa satırlar kapaklarını yeniden ister ve terk edilen
    /// modele geri yazılır. Bu yüzden solma bitince bırakılır. Detay sayfaları aynı
    /// modeli paylaştığı için detaydan detaya geçişte hemen bırakılır (yeni veri zaten
    /// yükleniyor).
    fn release_page_art(&mut self, prev: Page, next: Page) {
        let detail = |p: Page| matches!(p, Page::Album | Page::Artist | Page::Playlist);
        if detail(prev) && detail(next) {
            self.strip_page_art(prev);
            return;
        }
        let fade = self.ui().map_or(0, |ui| {
            ui.global::<crate::Animations>().get_pages_ms().max(0)
        });
        let wait = Duration::from_millis((f64::from(fade) * 0.38).ceil() as u64) + PAGE_FADE_MARGIN;
        slint::Timer::single_shot(wait, move || {
            with_pages(|p| {
                let shared = detail(prev) && detail(p.route.0);
                if p.route.0 != prev && !shared {
                    p.strip_page_art(prev);
                }
            });
        });
    }

    // --- Yönlendirme ---

    fn bump_route(&mut self) {
        self.route_gen += 1;
        self.page_gen += 1;
        self.cancel_song_link();
    }

    /// `AppState.page/route-id` değişti: sayfanın verisini yükler.
    pub fn route_changed(&mut self) {
        crate::diag::note_action("sayfa değişti");
        let Some(ui) = self.ui() else { return };
        let s = ui.global::<AppState>();
        let mut route = (s.get_page(), s.get_route_id().to_string());
        // Sanatçı sayfasının alt görünümleri (diskografi, beğenilenler) aynı sayfadır: `route`
        // hep yalın sanatçı kimliğini taşır, aralarında geçiş sayfayı yeniden yüklemez.
        let mut view = ArtistView::Main;
        if route.0 == Page::Artist {
            let (id, v) = ArtistView::parse(&route.1);
            (route.1, view) = (id.to_string(), v);
        }
        let same = route == self.route;
        if self.route.0 == Page::Artist {
            self.artist_leave(same, view);
        }
        let prev = std::mem::replace(&mut self.route, route.clone());
        if !same {
            // Yeni sayfanın kaynağı yüklenene kadar düğme "Çal" gösterir.
            self.detail_source = None;
            self.local_view = None;
            // Kapanan sayfadan geç gelen bir sıralama seçimi yeni sayfaya yazılmasın.
            self.lan_view = None;
            self.account_rows = None;
            self.unsorted_detail = None;
            self.detail_shown = None;
            // Ağı bekleyen önceki sayfaydı; bu sayfanın yüklemesi aşağıda başlar.
            self.detail_waiting = false;
            self.clear_playlist_selection();
            self.sync_source_active();
        }
        if !same {
            if prev.0 != route.0 || matches!(route.0, Page::Album | Page::Artist | Page::Playlist) {
                self.release_page_art(prev.0, route.0);
            }
            self.bump_route();
            if let Some(t) = &self.thumbs {
                t.bump();
            }
            self.pending.clear();
            self.close_menu();
            self.enrich_drop_suggestions(true);
        }
        if route.0 == Page::Artist {
            self.artist_enter(&route.1, view, !same, s.get_nav_back());
        }
        match route.0 {
            Page::Home => self.load_home(false),
            Page::Search => {
                if !same {
                    let s = ui.global::<SearchState>();
                    s.set_focus_seq(s.get_focus_seq() + 1);
                    self.prepare_search();
                }
                self.load_recent_searches();
            }
            Page::Library => {
                // Giriş: ilk kartlar yeni sırayla kurulur (ikinci bir yükleme ve kayma yok).
                let fresh = !self.dragging();
                if !self.load_library_in_order(route.1.as_str(), fresh) {
                    self.refresh_list_order(false);
                }
            }
            Page::Album | Page::Artist | Page::Playlist => {
                if !same || self.detail_waiting || ui.global::<DetailState>().get_status() == 2 {
                    // Bu yükleme karşılar; ağ yine yoksa `load_detail_net` yeniden işaretler.
                    self.detail_waiting = false;
                    self.load_detail(route.0, &route.1);
                }
            }
            Page::NowPlaying => {
                if !same {
                    ui.global::<NowState>()
                        .set_lyrics_visible(ui.global::<SettingsState>().get_lyrics_default());
                }
                self.request_now_art();
            }
            Page::Statistics => self.load_statistics(),
            Page::Settings => {
                self.load_settings();
                self.refresh_dl_settings();
            }
        }
    }

    fn navigate(&mut self, page: Page, id: &str) {
        if let Some(ui) = self.ui() {
            ui.global::<crate::Phone>().set_now_open(false);
        }
        let (page, id) = (page, id.to_string());
        // Shell ayrı RefCell'de; bu çağrı yalnız arayüz geri çağrılarından gelir.
        with_shell(|sh| sh.navigate(page, &id));
        self.route_changed();
    }

    // --- Ana sayfa ---

    fn invalidate_home_taste(&mut self) {
        self.home_pref_gen += 1;
        self.home_refetch = true;
    }

    /// Eşleşmiş cihazdan dinleme geldi ya da (`cleared`) burada da silindi: ana sayfa bir sonraki
    /// ziyarette yenilenir; silmede açık liste ve kenar çubuğu da yeniden okunur.
    pub fn history_synced(&mut self, cleared: bool) {
        self.home_loaded = None;
        self.invalidate_home_taste();
        if cleared {
            self.reload_library_and_sidebar();
            if self.is_smart_playlist_route() {
                self.reload_detail();
            }
        }
    }

    /// Hesaptan kitaplık aktarıldı: zevk profili yeniden kurulur, ana sayfa açıksa hemen
    /// yenilenir. Kullanıcı ilk açılış seçicisinde bir şey seçtiyse seçimi bozulmaz.
    fn home_library_changed(&mut self) {
        self.invalidate_home_taste();
        self.home_failed_at = None;
        if self.route.0 != Page::Home || (self.home_picker && !self.picker_untouched()) {
            return;
        }
        if self.home_loading {
            self.home_reload_after = true;
        } else {
            self.load_home(true);
        }
    }

    /// Yalnız hesap değişiminde çalışır. Aynı oturumun tazelenmesi rafları boşaltmaz.
    pub(super) fn home_account_changed(&mut self) {
        self.home_account_gen += 1;
        // Seçici bu hesapla açılmadı: yeniden giriş, dokunulmamış seçiciyi kapatır.
        self.home_picker_account = false;
        self.drop_account_detail();
        self.invalidate_home_taste();
        self.home_failed_at = None;
        self.home_raw = None;
        self.home_loaded = None;
        if !self.home_picker {
            self.card_tracks.clear();
            self.home_card_artists.clear();
            // Yerel geçmiş ve akıllı listeler, yeni hesap yanıtı beklenirken de görünür.
            self.render_home(self.home_recent.clone(), false);
        }
        if self.route.0 == Page::Home && !self.home_loading {
            self.load_home(!self.home_picker);
        }
    }

    /// Oturumla okunabilen tek ayrıntı sayfası uzak çalma listesidir (gizli liste, kişisel
    /// karışım): önbellekteki ve ekrandaki kopyası önceki hesabındır. Flowy'nin kendi (yerel,
    /// aktarılmış, ağdaki) listelerine dokunulmaz.
    fn drop_account_detail(&mut self) {
        self.detail_cache
            .retain(|((page, _), _)| *page != Page::Playlist);
        let (page, id) = self.route.clone();
        if page == Page::Playlist
            && matches!(PlaylistRoute::parse(&id), Some(PlaylistRoute::Remote(_)))
        {
            // Tazeleme sayılmasın (eski satırlar kalırdı): önce boşaltılır, sonra yeniden okunur.
            self.reset_detail(page, &id);
            self.reload_detail();
        } else if self.account_detail {
            // Başka sayfadayken önceki listenin satırları arayüz durumunda kalmasın.
            self.reset_detail(page, &id);
        }
    }

    /// Ana sayfa isteği döndü. Çerezin süresi istek sırasında dolmuş olabilir: ayarlar güncel
    /// durumu gösterir. `false`: hesap değişti, sonuç kullanılmaz.
    fn home_fetch_current(&mut self, account_gen: u64, caps: flowy_ytmusic::AccountCaps) -> bool {
        if let Some(ui) = self.ui() {
            super::account_library::set_caps(&ui, caps);
        }
        if self.home_account_gen != account_gen {
            self.home_stale_load();
            return false;
        }
        true
    }

    /// Depo "seçici sorulmalı" dedi; o sırada hesap değiştiyse karar geçersizdir.
    fn home_needs_onboarding(
        &mut self,
        account_gen: u64,
        hidden: Vec<flowy_store::HiddenArtist>,
        show_generic: bool,
    ) {
        if self.home_account_gen != account_gen {
            self.home_stale_load();
        } else {
            self.home_onboarding(hidden, show_generic);
        }
    }

    /// Önceki oturumla başlamış yüklemenin sonucu kullanılmaz.
    fn home_stale_load(&mut self) {
        self.home_loading = false;
        self.home_reload_after = false;
        if self.route.0 == Page::Home {
            self.load_home(true);
        }
    }

    /// Hesap aktarma penceresi kendiliğinden açılabilir mi: ana sayfa yüklenirken ya da ilk
    /// açılış seçicisi ekrandayken hayır.
    pub(super) fn home_allows_offer(&self) -> bool {
        self.ui().is_some_and(|ui| {
            let h = ui.global::<HomeState>();
            let setup = ui.global::<crate::SetupState>();
            if setup.get_active() {
                return setup.get_step() == 3;
            }
            !h.get_finishing() && (self.route.0 != Page::Home || matches!(h.get_status(), 1..=3))
        })
    }

    fn load_home(&mut self, force: bool) {
        if self.ui().is_some_and(|ui| {
            let setup = ui.global::<crate::SetupState>();
            setup.get_waiting() || setup.get_active()
        }) {
            return;
        }
        self.load_automatic();
        self.load_exclusions();
        // Oyun modu: yüklü ana sayfa yeniden çekilmez (kullanıcı "Yeniden dene" demedikçe).
        let held = !force && crate::game::background_held() && self.home_loaded.is_some();
        let fresh = held
            || (self.home_loaded.is_some_and(|t| t.elapsed() < HOME_TTL) && !self.home_refetch);
        let backoff = self
            .home_failed_at
            .is_some_and(|t| t.elapsed() < HOME_FAIL_BACKOFF);
        if self.home_loading {
            return;
        }
        if self.home_picker && !force {
            self.recheck_picker();
            return;
        }
        self.home_picker = false;
        if (fresh || backoff) && !force {
            // Öneriler taze; yalnız yerel "Son çalınanlar" ya da gizlenenler değişmiş olabilir.
            self.store(|st| {
                let recent = dedup_recent(
                    st.recent_plays(60)
                        .unwrap_or_default()
                        .into_iter()
                        .map(|(t, _)| t)
                        .collect(),
                );
                let hidden = st.hidden_artists().unwrap_or_default();
                let smart = super::smart_entries(st, super::card_art_px());
                post_pages(move |p| {
                    p.set_home_smart(smart);
                    p.home_recent_refresh(recent, hidden);
                });
            });
            return;
        }
        let Some(meta) = self.meta.clone() else {
            if let Some(ui) = self.ui() {
                let h = ui.global::<HomeState>();
                if self.meta_failed {
                    h.set_status(2);
                    h.set_message(t("Müzik servisi başlatılamadı. İnternet bağlantını kontrol edip yeniden dene.").into());
                    h.set_shelves(vec_model(Vec::new()));
                } else {
                    h.set_status(0);
                }
            }
            return;
        };
        self.home_loading = true;
        if let Some(ui) = self.ui()
            && ui.global::<HomeState>().get_shelves().row_count() == 0
        {
            ui.global::<HomeState>().set_status(0);
        }
        let has_account = meta.yt.capabilities().library;
        let gen_at_start = self.home_pref_gen;
        let account_gen = self.home_account_gen;
        self.store(move |st| {
            let recent = dedup_recent(
                st.recent_plays(60)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(t, _)| t)
                    .collect(),
            );
            let smart = super::smart_entries(st, super::card_art_px());
            post_pages(move |p| p.set_home_smart(smart));
            let use_history: bool = st.get(keys::HOME_PERSONALIZE).unwrap_or(true);
            let top = if use_history {
                st.home_top_artists(now_ms(), TOP_ARTIST_DAYS, TOP_ARTIST_LIMIT)
                    .unwrap_or_else(|e| {
                        warn(format!("en çok dinlenen sanatçılar okunamadı: {e:#}"));
                        Vec::new()
                    })
            } else {
                Vec::new()
            };
            let library = if use_history {
                imported_artists(st, TOP_ARTIST_LIMIT)
            } else {
                Vec::new()
            };
            let hidden = st.hidden_artists().unwrap_or_default();
            let seeds: Vec<SeedArtist> = st.get(keys::HOME_SEED_ARTISTS).unwrap_or_default();
            let genres: Vec<String> = st.get(keys::HOME_SEED_GENRES).unwrap_or_default();
            let done: bool = st.get(keys::HOME_ONBOARDING_DONE).unwrap_or(false);
            let show_generic: bool = st.get(keys::HOME_SHOW_GENERIC).unwrap_or(false);
            // Aktarılmış kitaplık da bir zevk sinyalidir: seçici sorulmaz.
            let has_history = !top.is_empty()
                || !recent.is_empty()
                || !library.is_empty()
                || st.liked_count().is_ok_and(|n| n > 0)
                || st.local_available_count().is_ok_and(|n| n > 0)
                || st.playlists().is_ok_and(|lists| !lists.is_empty());
            if needs_onboarding(has_history, has_account, &seeds, done) {
                post_pages(move |p| p.home_needs_onboarding(account_gen, hidden, show_generic));
                return;
            }
            // Oturum çerezi var ama süresi dolmuş olabilir: hesap rafı gelmezse seçici çıkar.
            let fallback = needs_onboarding(has_history, false, &seeds, done);
            let hidden_set = ArtistSet::from_hidden(&hidden);
            meta.clone().spawn(async move {
                let yt = meta.yt.clone();
                let account = yt.clone();
                let mut seeds = seeds;
                for artist in &mut seeds {
                    if !artist.id.starts_with("local:") {
                        continue;
                    }
                    let name = flowy_store::normalize_name(&artist.name);
                    let found = yt.search_artists(&artist.name).await.unwrap_or_default();
                    artist.id = found
                        .into_iter()
                        .find(|a| flowy_store::normalize_name(&a.name) == name)
                        .map(|a| a.id)
                        .unwrap_or_default();
                }
                if !genres.is_empty() {
                    seeds = resolve_genre_seeds(&yt, &seeds, &genres).await;
                }
                let raw = guarded(Box::pin(build_home_raw(
                    yt,
                    top,
                    library,
                    seeds,
                    hidden_set,
                    has_account,
                )))
                .await;
                post_pages(move |p| {
                    if !p.home_fetch_current(account_gen, account.capabilities()) {
                        return;
                    }
                    p.home_loaded(recent, hidden, show_generic, gen_at_start, fallback, raw);
                    if std::mem::take(&mut p.home_reload_after) && p.route.0 == Page::Home {
                        p.load_home(true);
                    }
                });
            });
        });
    }

    /// Akıllı liste kartları değiştiyse ana sayfa bir sonraki kuruluşta yenilenir.
    fn set_home_smart(&mut self, smart: Vec<SmartEntry>) {
        if self.home_smart != smart {
            self.home_smart = smart;
            self.home_dirty = true;
        }
    }

    fn home_recent_refresh(&mut self, recent: Vec<Track>, hidden: Vec<flowy_store::HiddenArtist>) {
        let keys: Vec<String> = recent.iter().map(track_key).collect();
        if self.home_loading || (self.home_loaded.is_none() && self.home_failed_at.is_none()) {
            return;
        }
        if keys == self.home_recent_keys && hidden == self.home_hidden && !self.home_dirty {
            return;
        }
        self.home_hidden = hidden;
        self.render_home(recent, false);
    }

    fn home_loaded(
        &mut self,
        recent: Vec<Track>,
        hidden: Vec<flowy_store::HiddenArtist>,
        show_generic: bool,
        gen_at_start: u64,
        fallback_onboarding: bool,
        raw: flowy_plugin_api::ProviderResult<HomeRaw>,
    ) {
        self.home_loading = false;
        // Yükleme sürerken gizleme ya da ayar değiştiyse bellekteki güncel değerler kalır.
        let changed = gen_at_start != self.home_pref_gen;
        self.home_hidden =
            hidden_after_load(hidden, &self.home_hidden, gen_at_start, self.home_pref_gen);
        if !changed {
            self.home_show_generic = show_generic;
        }
        let failed = match raw {
            Ok(r) => {
                if onboard_after_fetch(fallback_onboarding, &r) {
                    let hidden = self.home_hidden.clone();
                    let generic = self.home_show_generic;
                    self.home_onboarding(hidden, generic);
                    return;
                }
                self.home_raw = Some(r);
                self.home_loaded = Some(std::time::Instant::now());
                self.home_failed_at = None;
                if !changed {
                    self.home_refetch = false;
                }
                false
            }
            Err(e) => {
                warn(format!("ana sayfa alınamadı: {e}"));
                self.home_failed_at = Some(std::time::Instant::now());
                true
            }
        };
        self.render_home(recent, failed);
    }

    /// Rafları önbellekteki ham veriden kurar (ağ yok). `failed`: son ağ isteği başarısızdı.
    fn render_home(&mut self, recent: Vec<Track>, failed: bool) {
        self.home_recent_keys = recent.iter().map(track_key).collect();
        self.home_recent = recent.clone();
        self.home_dirty = false;
        let Some(ui) = self.ui() else { return };
        let h = ui.global::<HomeState>();
        let hidden = ArtistSet::from_hidden(&self.home_hidden);
        let mut recent = visible_recent(&recent, &hidden);
        recent.retain(|track| self.recommendable(track));
        let mut remote = self
            .home_raw
            .as_ref()
            .map(|r| compose_remote(r, &hidden, self.home_show_generic))
            .unwrap_or_default();
        for shelf in &mut remote {
            shelf.items.retain(|item| match item {
                flowy_plugin_api::MediaItem::Track(track) => self.recommendable(track),
                _ => true,
            });
        }
        let mut shelves = home_shelves(&recent, &remote, &self.home_smart);
        let automatic = self.automatic_shelf();
        let index = usize::from(!recent.is_empty());
        h.set_automatic_index(if automatic.is_some() {
            index as i32
        } else {
            -1
        });
        h.set_automatic_hint(
            automatic
                .as_ref()
                .map_or("", |(_, hint)| hint.as_str())
                .into(),
        );
        if let Some((shelf, _)) = automatic {
            // "Son çalınanlar" varsa hep en üstte kalır, otomatik listeler hemen ardından gelir.
            shelves.insert(index, shelf);
        }
        // Akıllı liste rafı her zaman vardır; boş/hata durumu yalnız onu sayarak gizlenmesin.
        let nothing = shelves
            .iter()
            .all(|s| s.title.as_str() == super::home::SHELF_SMART);
        // Şarkı kartları: rafın şarkı listesi ve dizini. Kart → ana sanatçı ("İlgilenmiyorum").
        self.card_tracks.clear();
        self.home_card_artists.clear();
        let recent_n = recent.len().min(super::home::SHELF_LIMIT);
        let mut shelf_tracks: Vec<Vec<Track>> = Vec::new();
        if !recent.is_empty() {
            for t in recent.iter().take(recent_n) {
                let m = flowy_plugin_api::MediaItem::Track(t.clone());
                if let Some(a) = primary_artist(&m) {
                    self.home_card_artists
                        .insert(format!("track|{}", track_key(t)), a);
                }
            }
            shelf_tracks.push(recent.into_iter().take(recent_n).collect());
        }
        for s in &remote {
            for m in s.items.iter().take(super::home::SHELF_LIMIT) {
                if let Some(a) = primary_artist(m) {
                    let card = super::media_card(m);
                    self.home_card_artists
                        .entry(format!("{}|{}", card.kind, card.id))
                        .or_insert(a);
                }
            }
            let ts: Vec<Track> = s
                .items
                .iter()
                .take(super::home::SHELF_LIMIT)
                .filter_map(|m| match m {
                    flowy_plugin_api::MediaItem::Track(t) => Some(t.clone()),
                    _ => None,
                })
                .collect();
            shelf_tracks.push(ts);
        }
        for ts in shelf_tracks {
            for (i, t) in ts.iter().enumerate() {
                self.card_tracks
                    .entry(track_key(t))
                    .or_insert_with(|| (ts.clone(), i));
            }
        }
        let toast_failed = failed;
        let failed = failed || (self.home_raw.is_none() && self.home_failed_at.is_some());
        if nothing {
            h.set_status(if failed { 2 } else { 3 });
            h.set_message(
                if failed {
                    t("Ana sayfa yüklenemedi. İnternet bağlantını kontrol edip yeniden dene.")
                } else {
                    t("Şu an gösterilecek öneri yok. Biraz müzik dinledikçe ana sayfa sana göre dolar.")
                }
                .into(),
            );
            h.set_shelves(vec_model(Vec::new()));
            return;
        }
        if toast_failed {
            toast(t(
                "Öneriler yüklenemedi; yalnız son çalınanlar gösteriliyor",
            ));
        }
        h.set_shelves(shelves_model(shelves));
        h.set_status(1);
    }

    /// Gizleme ya da ayar değişti: ana sayfa açıksa raflar önbellekten yeniden kurulur,
    /// değilse dönüşte kurulur.
    fn rerender_home(&mut self) {
        if self.home_loaded.is_none() {
            return;
        }
        if self.route.0 == Page::Home && !self.home_loading {
            let recent = self.home_recent.clone();
            self.render_home(recent, false);
        } else {
            self.home_dirty = true;
        }
    }

    // --- Ana sayfa: ilk açılış seçicisi ---

    fn home_onboarding(&mut self, hidden: Vec<flowy_store::HiddenArtist>, show_generic: bool) {
        self.home_loading = false;
        self.home_picker = true;
        self.home_picker_account = self
            .meta
            .as_ref()
            .is_some_and(|m| m.yt.capabilities().library);
        self.home_hidden = hidden;
        self.home_show_generic = show_generic;
        let Some(ui) = self.ui() else { return };
        let h = ui.global::<HomeState>();
        h.set_shelves(vec_model(Vec::new()));
        h.set_finishing(false);
        self.sync_seed_models();
        h.set_status(4);
        // Seçicinin altında ülkede popüler şarkılar (bir istek; listeler yoksa yedek arama).
        let Some(meta) = self.meta.clone() else {
            return;
        };
        meta.clone().spawn(async move {
            let yt = meta.yt.clone();
            let title = flowy_ytmusic::region::popular_title(yt.region_code());
            let res = guarded(Box::pin(async move { yt.popular_tracks().await })).await;
            post_pages(move |p| match res {
                Ok(tracks) => p.picker_popular(title, tracks),
                Err(e) => warn(format!("ülkede popüler şarkılar alınamadı: {e}")),
            });
        });
    }

    /// Seçiciye dönüldü: kullanıcı bir şey seçmediyse ve artık dinleme geçmişi ya da yeni
    /// bağlanmış bir hesap varsa seçici kapanır ve öneriler yüklenir.
    fn recheck_picker(&mut self) {
        if !self.picker_untouched() {
            return;
        }
        let account_now = self
            .meta
            .as_ref()
            .is_some_and(|m| m.yt.capabilities().library);
        if leave_picker(false, account_now, self.home_picker_account) {
            self.close_picker_and_load();
            return;
        }
        self.store(|st| {
            let use_history: bool = st.get(keys::HOME_PERSONALIZE).unwrap_or(true);
            let has_history = st.recent_plays(1).is_ok_and(|v| !v.is_empty())
                || (use_history
                    && st
                        .home_top_artists(now_ms(), TOP_ARTIST_DAYS, 1)
                        .is_ok_and(|v| !v.is_empty()))
                || (use_history && !imported_artists(st, 1).is_empty());
            if has_history {
                post_pages(|p| {
                    if p.picker_untouched() {
                        p.close_picker_and_load();
                    }
                });
            }
        });
    }

    /// Seçicide sanatçı ya da tür seçilmedi ve "Devam et" sürmüyor.
    fn picker_untouched(&self) -> bool {
        self.home_picker
            && !self.home_loading
            && self.seed_picked.is_empty()
            && self.selected_genres().is_empty()
            && !self
                .ui()
                .is_some_and(|ui| ui.global::<HomeState>().get_finishing())
    }

    fn close_picker_and_load(&mut self) {
        self.home_picker = false;
        self.load_home(true);
    }

    /// Seçici hâlâ açıksa altına ülke rafını koyar (gizlenen sanatçılar hariç).
    fn picker_popular(&mut self, title: String, tracks: Vec<Track>) {
        if !self.home_picker {
            return;
        }
        let hidden = ArtistSet::from_hidden(&self.home_hidden);
        // İlk açılışta geçmiş yok: öneri süzgeci muafiyetsiz uygulanır.
        let clean = super::home::clean_popular(&tracks, &ArtistSet::default());
        let tracks: Vec<Track> = visible_recent(&clean, &hidden)
            .into_iter()
            .filter(|track| self.recommendable(track))
            .take(super::home::SHELF_LIMIT)
            .collect();
        if tracks.is_empty() {
            return;
        }
        let shelf = flowy_plugin_api::HomeShelf {
            title,
            items: tracks
                .iter()
                .cloned()
                .map(flowy_plugin_api::MediaItem::Track)
                .collect(),
        };
        self.card_tracks.clear();
        self.home_card_artists.clear();
        for (i, t) in tracks.iter().enumerate() {
            self.card_tracks.insert(track_key(t), (tracks.clone(), i));
            if let Some(a) = primary_artist(&flowy_plugin_api::MediaItem::Track(t.clone())) {
                self.home_card_artists
                    .insert(format!("track|{}", track_key(t)), a);
            }
        }
        if let Some(ui) = self.ui() {
            ui.global::<HomeState>()
                .set_shelves(shelves_model(picker_shelves(&[], &[shelf])));
        }
    }

    pub(crate) fn setup_taste(&mut self, genres: &[String], artists: &[SeedArtist]) {
        let Some(ui) = self.ui() else { return };
        self.seed_picked = artists.to_vec();
        self.seed_results.clear();
        let h = ui.global::<HomeState>();
        h.set_genre_on(vec_model(
            GENRES
                .iter()
                .map(|g| genres.iter().any(|v| v == g))
                .collect(),
        ));
        self.sync_seed_models();
    }

    pub(crate) fn setup_finished(&mut self, consent: bool) {
        if let Some(ui) = self.ui() {
            ui.global::<SettingsState>().set_counter(consent);
        }
        self.update_counter_access(consent);
        self.setup_taste(&[], &[]);
        self.home_picker = false;
        self.home_library_changed();
    }

    fn sync_seed_models(&self) {
        let Some(ui) = self.ui() else { return };
        let h = ui.global::<HomeState>();
        // Seçim sırasında arama sonuçları yenilenir. Görseli kimliğe göre
        // yeni satıra taşı, kayıtlı zevk seçimlerine URL ekleme.
        let previous: HashMap<_, _> = h
            .get_seed_results()
            .iter()
            .chain(h.get_seed_picked().iter())
            .map(|a| (a.id.clone(), a))
            .collect();
        let chip = |id: &str, name: &str, art_url: SharedString| SeedChip {
            id: id.into(),
            name: super::ui_text(name),
            initials: name
                .split_whitespace()
                .filter_map(|word| word.chars().find(|c| c.is_alphanumeric()))
                .take(2)
                .flat_map(char::to_uppercase)
                .take(2)
                .collect::<String>()
                .into(),
            art: previous
                .get(id)
                .filter(|a| a.art_url == art_url)
                .map(|a| a.art.clone())
                .unwrap_or_default(),
            art_url,
        };
        h.set_seed_results(vec_model(
            self.seed_results
                .iter()
                .map(|a| {
                    chip(
                        &a.id,
                        &a.name,
                        super::thumb_url(&a.thumbnails, card_art_px()),
                    )
                })
                .collect(),
        ));
        h.set_seed_picked(vec_model(
            self.seed_picked
                .iter()
                .map(|a| {
                    let url = previous
                        .get(a.id.as_str())
                        .map(|s| s.art_url.clone())
                        .unwrap_or_default();
                    chip(&a.id, &a.name, url)
                })
                .collect(),
        ));
    }

    fn toggle_genre(&self, i: i32) {
        let Some(ui) = self.ui() else { return };
        let h = ui.global::<HomeState>();
        let m = h.get_genre_on();
        let mut v: Vec<bool> = (0..GENRES.len())
            .map(|k| m.row_data(k).unwrap_or(false))
            .collect();
        let on = v.iter().filter(|x| **x).count();
        if let Some(x) = usize::try_from(i).ok().and_then(|i| v.get_mut(i)) {
            if !*x && on >= MAX_GENRE_SEARCHES {
                toast(t("En fazla 4 tür seçebilirsin"));
                return;
            }
            *x = !*x;
        }
        h.set_genre_on(vec_model(v));
    }

    fn selected_genres(&self) -> Vec<String> {
        let Some(ui) = self.ui() else {
            return Vec::new();
        };
        let m = ui.global::<HomeState>().get_genre_on();
        GENRES
            .iter()
            .enumerate()
            .filter(|(k, _)| m.row_data(*k).unwrap_or(false))
            .map(|(_, g)| (*g).to_string())
            .collect()
    }

    fn seed_search(&mut self, text: SharedString) {
        self.seed_gen += 1;
        let gen_ = self.seed_gen;
        let q = text.trim().to_string();
        let Some(ui) = self.ui() else { return };
        if q.is_empty() {
            self.seed_timer.stop();
            self.seed_results.clear();
            self.sync_seed_models();
            ui.global::<HomeState>().set_seed_status(0);
            return;
        }
        ui.global::<HomeState>().set_seed_status(1);
        self.seed_timer
            .start(slint::TimerMode::SingleShot, DEBOUNCE, move || {
                with_pages(|p| p.fetch_seed_artists(gen_, q.clone()))
            });
    }

    fn fetch_seed_artists(&mut self, gen_: u64, q: String) {
        if gen_ != self.seed_gen {
            return;
        }
        let Some(meta) = self.meta.clone() else {
            if let Some(ui) = self.ui() {
                ui.global::<HomeState>().set_seed_status(4);
            }
            return;
        };
        meta.clone().spawn(async move {
            let yt = meta.yt.clone();
            let res = guarded(async move { yt.search_artists(&q).await }).await;
            post_pages(move |p| {
                if gen_ != p.seed_gen {
                    return;
                }
                let status = match res {
                    Ok(v) => {
                        let picked: HashSet<String> =
                            p.seed_picked.iter().map(|s| s.id.clone()).collect();
                        p.seed_results = v
                            .into_iter()
                            .filter(|a| !a.id.is_empty() && !picked.contains(&a.id))
                            .take(SEED_RESULTS)
                            .collect();
                        if p.seed_results.is_empty() { 3 } else { 2 }
                    }
                    Err(e) => {
                        warn(format!("sanatçı araması yapılamadı: {e}"));
                        p.seed_results.clear();
                        4
                    }
                };
                p.sync_seed_models();
                if let Some(ui) = p.ui() {
                    ui.global::<HomeState>().set_seed_status(status);
                }
            });
        });
    }

    fn pick_seed(&mut self, id: &str) {
        let Some(i) = self.seed_results.iter().position(|a| a.id == id) else {
            return;
        };
        if self.seed_picked.len() >= SEED_PICK_LIMIT {
            toast(t("En fazla 10 sanatçı seçebilirsin"));
            return;
        }
        let a = self.seed_results.remove(i);
        if !self.seed_picked.iter().any(|s| s.id == a.id) {
            self.seed_picked.push(SeedArtist {
                id: a.id,
                name: a.name,
            });
        }
        self.sync_seed_models();
    }

    fn unpick_seed(&mut self, id: &str) {
        if let Some(i) = self.seed_picked.iter().position(|a| a.id == id) {
            self.seed_picked.remove(i);
            self.sync_seed_models();
        }
    }

    fn finish_onboarding(&mut self) {
        let genres = self.selected_genres();
        let picked = self.seed_picked.clone();
        if genres.is_empty() && picked.is_empty() {
            toast(t(
                "Bir tür ya da sanatçı seç; istersen “Geç” de diyebilirsin",
            ));
            return;
        }
        let Some(meta) = self.meta.clone() else {
            toast(t("Müzik servisi henüz hazır değil"));
            return;
        };
        let Some(ui) = self.ui() else { return };
        let h = ui.global::<HomeState>();
        if h.get_finishing() {
            return;
        }
        h.set_finishing(true);
        meta.clone().spawn(async move {
            let yt = meta.yt.clone();
            // Türler sağlayıcıda sanatçı aramasıyla tohum sanatçılara çevrilir (tür başına
            // bir istek, sırayla). Başarısız tür atlanır.
            let seeds = resolve_genre_seeds(&yt, &picked, &genres).await;
            post_pages(move |p| p.onboarding_resolved(seeds, genres));
        });
    }

    fn onboarding_resolved(&mut self, seeds: Vec<SeedArtist>, genres: Vec<String>) {
        if let Some(ui) = self.ui() {
            ui.global::<HomeState>().set_finishing(false);
        }
        if seeds.is_empty() {
            toast(t(
                "Seçimlerin için sanatçı bulunamadı. İnternet bağlantını kontrol edip yeniden dene.",
            ));
            return;
        }
        self.seed_picked.clear();
        self.seed_results.clear();
        self.store(move |st| {
            let entries = [
                (keys::HOME_SEED_ARTISTS, serde_json::to_value(&seeds)),
                (keys::HOME_SEED_GENRES, serde_json::to_value(&genres)),
                (keys::HOME_ONBOARDING_DONE, serde_json::to_value(true)),
            ];
            let entries: Vec<(&str, serde_json::Value)> = entries
                .into_iter()
                .filter_map(|(k, v)| v.ok().map(|v| (k, v)))
                .collect();
            if let Err(e) = st.set_settings(&entries) {
                warn(format!("ilk açılış seçimleri kaydedilemedi: {e:#}"));
                toast(t("Seçimler kaydedilemedi"));
                return;
            }
            post_pages(|p| p.load_home(true));
        });
    }

    fn skip_onboarding(&mut self) {
        // "Devam et" sürerken "Geç" yok sayılır (çift yükleme olmasın).
        if self
            .ui()
            .is_some_and(|ui| ui.global::<HomeState>().get_finishing())
        {
            return;
        }
        self.store(|st| {
            if let Err(e) = st.set(keys::HOME_ONBOARDING_DONE, &true) {
                warn(format!("ilk açılış seçimi kaydedilemedi: {e:#}"));
            }
            post_pages(|p| p.load_home(true));
        });
    }

    // --- Ana sayfa: gizlenen sanatçılar ---

    fn hide_card_artist(&mut self, card: &CardItem) {
        let key = format!("{}|{}", card.kind, card.id);
        let Some((id, name)) = self.home_card_artists.get(&key).cloned() else {
            return;
        };
        self.store(move |st| match st.hide_artist(id.as_deref(), &name) {
            Ok(Some(row)) => post_pages(move |p| p.artist_hidden(row)),
            Ok(None) => {}
            Err(e) => {
                warn(format!("sanatçı gizlenemedi: {e:#}"));
                toast(t("Sanatçı gizlenemedi"));
            }
        });
    }

    fn artist_hidden(&mut self, row: flowy_store::HiddenArtist) {
        let name = super::safe_text(&row.name, 60);
        let text = tf("“{name}” ana sayfada gösterilmeyecek", &[("name", &name)]);
        self.artist_hidden_with(row, &text);
    }

    /// Sanatçı gizlendi (ana sayfa, akıllı karıştırma, radyo): bildirim metni çağırandan,
    /// "Geri al" gizlemeyi kaldırır.
    fn artist_hidden_with(&mut self, row: flowy_store::HiddenArtist, text: &str) {
        self.invalidate_home_taste();
        self.home_hidden.retain(|h| h.key != row.key);
        self.home_hidden.insert(0, row.clone());
        self.rerender_home();
        self.load_hidden_artists();
        let key = row.key.clone();
        let text = text.to_string();
        with_shell(|sh| {
            sh.show_undo_toast(&text, move || {
                // Bildirim Shell ödünç alınmışken çalışır; geri alma sonraki turda.
                post_pages(move |p| p.unhide_artist(key));
            })
        });
    }

    fn unhide_artist(&mut self, key: String) {
        self.store(move |st| match st.unhide_artist(&key) {
            Ok(gone) => post_pages(move |p| {
                // Açılan sanatçının sayfası önceki yüklemede alınmadı: sonraki girişte yenile.
                p.invalidate_home_taste();
                p.home_hidden.retain(|h| !gone.contains(&h.key));
                p.rerender_home();
                p.load_hidden_artists();
                p.reload_library_and_sidebar();
            }),
            Err(e) => {
                warn(format!("gizleme kaldırılamadı: {e:#}"));
                toast(t("Gizleme kaldırılamadı"));
            }
        });
    }

    fn set_track_block(&self, track: Track, blocked: bool) {
        if crate::listen_together::guest_blocks(&AppCommand::TrackBlockChanged {
            track: track.clone(),
            blocked,
        }) {
            return;
        }
        self.store(move |st| {
            let result = if blocked {
                st.block_track(&track)
            } else {
                st.unblock_track(&track.provider, &track.id)
            };
            match result {
                Ok(()) => post_pages(move |p| {
                    p.send_quiet(AppCommand::TrackBlockChanged { track, blocked });
                    p.load_blocked_tracks();
                    toast(if blocked {
                        "Şarkı çalma engeli listesine eklendi"
                    } else {
                        "Çalma engeli kaldırıldı"
                    });
                }),
                Err(e) => {
                    warn(format!("çalma engeli değiştirilemedi: {e:#}"));
                    toast("Çalma engeli değiştirilemedi");
                }
            }
        });
    }

    fn load_blocked_tracks(&self) {
        self.store(|st| match st.blocked_tracks() {
            Ok(rows) => post_pages(move |p| {
                let Some(ui) = p.ui() else { return };
                ui.global::<SettingsState>().set_blocked_tracks(vec_model(
                    rows.iter()
                        .map(|t| HiddenArtistRow {
                            name: super::ui_text(&t.title),
                            key: super::ui_text(
                                &t.artists
                                    .iter()
                                    .map(|a| a.name.as_str())
                                    .collect::<Vec<_>>()
                                    .join(", "),
                            ),
                        })
                        .collect(),
                ));
                p.blocked_tracks = rows;
            }),
            Err(e) => warn(format!("çalma engeli listesi okunamadı: {e:#}")),
        });
    }

    fn load_hidden_artists(&self) {
        self.store(|st| {
            let rows = st.hidden_artists().unwrap_or_default();
            post_pages(move |p| {
                let Some(ui) = p.ui() else { return };
                ui.global::<SettingsState>().set_hidden_artists(vec_model(
                    rows.iter()
                        .map(|h| HiddenArtistRow {
                            key: h.key.as_str().into(),
                            name: super::ui_text(&h.name),
                        })
                        .collect(),
                ));
            });
        });
    }

    // --- Arama ---

    fn load_recent_searches(&self) {
        self.store(|st| {
            let recent = st.recent_searches().unwrap_or_default();
            let opened = st.opened_searches();
            post_pages(move |p| {
                if let Some(ui) = p.ui() {
                    let search = ui.global::<SearchState>();
                    let mut cards: Vec<CardItem> = opened.into_iter().map(opened_card).collect();
                    keep_art(&mut cards, &search.get_opened());
                    search.set_opened(vec_model(cards));
                    ui.global::<SearchState>().set_recent(vec_model(
                        recent
                            .into_iter()
                            .take(if ui.global::<crate::Phone>().get_active() {
                                20
                            } else {
                                15
                            })
                            .map(SharedString::from)
                            .collect(),
                    ));
                }
            });
        });
    }

    fn search_edited(&mut self, text: SharedString) {
        self.cancel_song_link();
        self.suggest_gen += 1;
        let Some(key) = debounce_key(&text) else {
            // Boş sorguda istek yok; sonuçlar kapanır, son aramalar görünür.
            self.search_gen += 1;
            if let Some(ui) = self.ui() {
                self.search_timer.stop();
                let s = ui.global::<SearchState>();
                s.set_suggestions(vec_model(Vec::new()));
                s.set_status(0);
            }
            self.load_recent_searches();
            return;
        };
        if self.ui().is_none() {
            return;
        }
        let seq = self.suggest_gen;
        self.search_timer
            .start(slint::TimerMode::SingleShot, DEBOUNCE, move || {
                with_pages(|p| p.fetch_suggestions(seq, key.clone()))
            });
    }

    fn fetch_suggestions(&mut self, seq: u64, key: String) {
        if seq != self.suggest_gen {
            return;
        }
        let Some(meta) = self.meta.clone() else {
            return;
        };
        meta.clone().spawn(async move {
            let yt = meta.yt.clone();
            let res = guarded(async move { yt.search_suggestions(&key).await }).await;
            post_pages(move |p| {
                if seq != p.suggest_gen {
                    return;
                }
                let Some(ui) = p.ui() else { return };
                let list = match res {
                    Ok(v) => v.into_iter().take(8).map(SharedString::from).collect(),
                    Err(e) => {
                        warn(format!("öneriler alınamadı: {e}"));
                        Vec::new()
                    }
                };
                ui.global::<SearchState>().set_suggestions(vec_model(list));
            });
        });
    }

    fn search_submit(&mut self, text: SharedString) {
        let Some(q) = debounce_key(&text) else { return };
        // Yeni arama bekleyen şarkı bağlantısı çözümünü ve önerileri geçersiz kılar.
        self.cancel_song_link();
        self.pinned_search_track = None;
        self.suggest_gen += 1;
        self.search_gen += 1;
        let Some(ui) = self.ui() else { return };
        self.search_timer.stop();
        let s = ui.global::<SearchState>();
        s.set_text(q.as_str().into());
        s.set_suggestions(vec_model(Vec::new()));
        s.set_status(1);
        s.set_more_status(0);
        s.set_touched(false);
        s.set_top_kind(0);
        s.set_result_query(q.as_str().into());
        self.search_failed = false;
        // Yerel sonuçlar YouTube'u beklemez (çevrimdışıyken de gelir).
        self.clear_local_search();
        self.search_local(&q);
        self.search_own(self.search_gen, q.clone());
        if self.meta.is_some() {
            self.note_recent_search(&q);
        }
        self.search_fetch(self.search_gen, q);
    }

    /// Şarkılar sekmesi: ek sayfaları ister. Var olan sıra korunur, yeni şarkılar sona eklenir.
    fn search_more(&mut self) {
        self.cancel_song_link();
        let Some(ui) = self.ui() else { return };
        let s = ui.global::<SearchState>();
        if s.get_status() != 2 || s.get_more_status() == 2 {
            return;
        }
        // Düğmeye basmak ya da sona kaydırmak: görünen satırlar artık yerinde kalır.
        s.set_touched(true);
        if self.search_failed {
            // Yalnız kendi şarkıların listeleniyor: ilk arama baştan denenir.
            let q = s.get_result_query();
            self.search_submit(q);
            return;
        }
        self.search_more_page();
    }

    /// Sıradaki ek sonuç sayfasını ister.
    fn search_more_page(&mut self) {
        let Some(ui) = self.ui() else { return };
        let s = ui.global::<SearchState>();
        let pages = self.search_more_pages + 1;
        if pages > SEARCH_MORE_PAGES {
            s.set_more_status(0);
            return;
        }
        let Some(meta) = self.meta.clone() else {
            // Servis sonradan düştü: yeniden kurulur, hazır olunca arama sürer.
            self.retry_core();
            self.search_waits_for_meta = true;
            s.set_more_status(3);
            return;
        };
        let q = s.get_result_query().to_string();
        s.set_more_status(2);
        let seq = self.search_gen;
        let tx = self.store_tx.clone();
        meta.clone().spawn(async move {
            let yt = meta.yt.clone();
            let q2 = q.clone();
            let res = guarded(async move { yt.search_tracks_more(&q2, pages).await })
                .await
                .map(|tracks| flowy_plugin_api::SearchResults {
                    tracks,
                    albums: vec![],
                    artists: vec![],
                    playlists: vec![],
                });
            personalized(&tx, q, Join::None, res, move |res, _| {
                post_pages(move |p| p.search_more_done(seq, pages, res));
            });
        });
    }

    fn search_more_done(
        &mut self,
        seq: u64,
        pages: usize,
        res: flowy_plugin_api::ProviderResult<(flowy_plugin_api::SearchResults, TopKind)>,
    ) {
        if seq != self.search_gen {
            return;
        }
        let Some(ui) = self.ui() else { return };
        let s = ui.global::<SearchState>();
        let (r, _) = match res {
            Ok(r) => r,
            Err(e) => {
                warn(format!("ek arama sonuçları alınamadı: {e}"));
                s.set_more_status(3);
                self.search_request_failed(seq);
                return;
            }
        };
        self.search_more_pages = pages;
        self.search_net_back = 0;
        let grew = self.append_search_tracks(r.tracks);
        s.set_more_status(if grew && pages < SEARCH_MORE_PAGES {
            1
        } else {
            0
        });
    }

    // --- Hızlı arama paleti ---

    fn palette_show(&mut self) {
        let Some(ui) = self.ui() else { return };
        let p = ui.global::<PaletteState>();
        // En fazla üç bulanık alan: palet açıkken kuyruk çekmecesi kapanır.
        ui.global::<AppState>().set_queue_open(false);
        self.close_menu();
        self.prepare_search();
        p.set_open(true);
    }

    fn palette_edited(&mut self, text: SharedString) {
        self.palette_gen += 1;
        let Some(ui) = self.ui() else { return };
        let ps = ui.global::<PaletteState>();
        // Çalma listesi bağlantısı: aramak yerine "Bu listeyi aktar" önerilir.
        if let Some((row, target)) = super::palette_import_item(&text) {
            self.palette_timer.stop();
            self.palette_targets = vec![target];
            ps.set_items(vec_model(vec![row]));
            ps.set_selected(0);
            ps.set_status(2);
            return;
        }
        let Some(key) = debounce_key(&text) else {
            self.palette_timer.stop();
            ps.set_status(0);
            ps.set_items(vec_model(Vec::new()));
            ps.set_selected(-1);
            self.palette_targets.clear();
            return;
        };
        // Eski sorgunun sonuçları artık geçersiz: Enter bayat bir şarkıyı çalmasın.
        ps.set_status(1);
        ps.set_items(vec_model(Vec::new()));
        ps.set_selected(-1);
        ps.set_touched(false);
        self.palette_targets.clear();
        let seq = self.palette_gen;
        self.palette_timer
            .start(slint::TimerMode::SingleShot, DEBOUNCE, move || {
                with_pages(|p| p.palette_fetch(seq, key.clone()))
            });
    }

    fn palette_move(&mut self, delta: i32) {
        let Some(ui) = self.ui() else { return };
        let ps = ui.global::<PaletteState>();
        ps.set_touched(true);
        ps.set_selected(move_selection(
            ps.get_selected(),
            delta,
            self.palette_targets.len(),
        ));
    }

    fn palette_activate(&mut self, i: i32, key: &str, mode: i32) {
        let i = self.palette_row(i, key);
        let Some(target) = usize::try_from(i)
            .ok()
            .and_then(|i| self.palette_targets.get(i).cloned())
        else {
            return;
        };
        if mode != 0 && !matches!(target, PaletteTarget::Play(_)) {
            return;
        }
        // Kapanınca satırlar boşalır: açılanın adı ve kapağı önceden alınır.
        let shown = self
            .ui()
            .zip(usize::try_from(i).ok())
            .and_then(|(ui, i)| ui.global::<PaletteState>().get_items().row_data(i))
            .map(|row| CardItem {
                title: row.title,
                subtitle: row.subtitle,
                art_url: row.art_url,
                ..Default::default()
            });
        self.palette_close();
        let query = std::mem::take(&mut self.palette_query);
        match target {
            PaletteTarget::Play(t) => {
                self.remember_song(&query, &t);
                self.send(super::search::spotlight_track(t, mode))
            }
            PaletteTarget::Open(page, id) => {
                self.remember_opened(&query, page, &id);
                if let Some(mut card) = shown {
                    card.id = id.as_str().into();
                    card.kind = match page {
                        Page::Artist => "artist",
                        Page::Album => "album",
                        _ => "playlist",
                    }
                    .into();
                    self.note_opened_search(&query, &card);
                }
                self.navigate(page, &id)
            }
            // Sayfa durumu şu an ödünç alınmış: pencere bir sonraki turda açılır.
            PaletteTarget::Import(input) => {
                slint::Timer::single_shot(Duration::ZERO, move || super::import::show_input(input))
            }
        }
    }

    fn palette_close(&mut self) {
        self.palette_gen += 1;
        self.palette_timer.stop();
        if let Some(ui) = self.ui() {
            let ps = ui.global::<PaletteState>();
            ps.set_open(false);
            ps.set_text(SharedString::new());
            ps.set_items(vec_model(Vec::new()));
            ps.set_status(0);
            ps.set_selected(-1);
        }
        self.palette_targets.clear();
    }

    // --- Kütüphane ---

    fn load_offline_library(&mut self) {
        let Some(ui) = self.ui() else { return };
        let l = ui.global::<LibraryState>();
        // Zaten ekrandaysa yenisi gelene kadar kalır (kaydırması bozulmaz).
        let refresh = self.offline_shown == Some(self.page_gen);
        if !refresh {
            l.set_offline_status(0);
            l.set_offline_tracks(vec_model(Vec::new()));
            self.lists.remove("offline");
        }
        self.offline_seq += 1;
        let seq = self.offline_seq;
        let route = self.route_gen;
        let cache = self.offline_cache.clone();
        // LAN hizmeti thread-local'dır: arayüz iş parçacığında alınır, depo işine taşınır.
        let lan = super::devices::service();
        self.store(move |st| {
            let tracks = super::library::offline_tracks(st, cache.as_deref(), lan);
            post_pages(move |p| {
                let Some(ui) = p.ui() else { return };
                let l = ui.global::<LibraryState>();
                if seq != p.offline_seq || route != p.route_gen || !l.get_offline_only() {
                    return;
                }
                let mut rows: Vec<_> = tracks
                    .iter()
                    .enumerate()
                    .map(|(i, t)| super::track_row(t, i + 1, p.is_hearted(&track_key(t))))
                    .collect();
                p.decorate_rows(&mut rows);
                for row in &mut rows {
                    // Süzgeç ağ isteği başlatmaz: yerel kapaklar dışında yer tutucu.
                    if !row.art_url.starts_with(flowy_store::LOCAL_COVER_URL_PREFIX) {
                        row.art_url = "".into();
                    }
                    row.dimmed = false;
                }
                l.set_offline_status(if rows.is_empty() { 3 } else { 1 });
                if super::row_sync::sync_tracks(&l.get_offline_tracks(), rows.clone()).is_none() {
                    l.set_offline_tracks(vec_model(rows));
                }
                p.offline_shown = Some(p.page_gen);
                p.lists.insert("offline", tracks);
            });
        });
    }

    fn load_library(&mut self, route_id: &str) {
        self.load_library_in_order(route_id, false);
    }

    /// `fresh`: dinlenme sırası bu okumada yenilenir. Yanlış dönerse görünüm kart okumaz ve
    /// sıra ayrıca yenilenmelidir.
    fn load_library_in_order(&mut self, route_id: &str, fresh: bool) -> bool {
        self.lib_folder = route_id
            .strip_prefix(FOLDER_PREFIX)
            .and_then(|n| n.parse().ok());
        let Some(ui) = self.ui() else { return false };
        let l = ui.global::<LibraryState>();
        if ui.global::<crate::Phone>().get_active()
            && l.get_offline_only()
            && self.lib_folder.is_none()
        {
            l.set_in_folder(false);
            self.load_offline_library();
            return false;
        }
        let filter = LibraryFilter::from_index(l.get_filter());
        let sort = sort_from_index(l.get_sort());
        let most_played = l.get_sort() == super::library::SORT_MOST_PLAYED;
        let desktop_sort = if ui.global::<crate::Phone>().get_active() {
            -1
        } else {
            l.get_sort()
        };
        let folder = self.lib_folder;
        let seq = self.route_gen;
        // İndirilenler sekmesi (filtre 4): kartlar yerine indirme listesi.
        if l.get_filter() == 4 && folder.is_none() {
            self.load_downloads_list();
            return false;
        }
        // Etiketler süzgeci (filtre 5): çipler ve seçililerin hepsine sahip şarkılar.
        if l.get_filter() == personal_ctl::TAG_FILTER && folder.is_none() {
            self.load_tag_view();
            return false;
        }
        // Cihazlarımdan (filtre 6): bağlı bilgisayarların kartları.
        if l.get_filter() == lan_ctl::LAN_FILTER && folder.is_none() {
            self.load_lan_cards();
            return false;
        }
        if l.get_items().row_count() == 0 {
            l.set_status(0);
        }
        self.store(move |st| {
            // Sayaç anahtarlardan; şarkılar yalnız sanatçı/albüm türetmek için (o süzgeçlerde
            // Android'de birleşik ve sınırlı, aksi hâlde yalnız yerel).
            let liked_count = super::library::liked_count_ui(st).unwrap_or(0);
            let liked = if matches!(filter, LibraryFilter::Artists | LibraryFilter::Albums) {
                super::library::liked_for_ui(st).unwrap_or_default()
            } else {
                st.liked().unwrap_or_default()
            };
            let playlists = if desktop_sort == 4 {
                st.sidebar_playlists().unwrap_or_default()
            } else {
                st.playlists_sorted(sort).unwrap_or_default()
            };
            let played = if desktop_sort == 0 {
                st.played_sources().unwrap_or_default()
            } else {
                Vec::new()
            };
            let (reordered, stats) = super::library::order_for_view(st, fresh, most_played);
            // "Tümü" + "En çok dinlenenler": kenar çubuğunun aday kümesi sayfada da görünür.
            let mixed = if most_played && matches!(filter, LibraryFilter::All) && folder.is_none() {
                super::library::mixed_cards(st, &stats)
            } else {
                Vec::new()
            };
            let folders = st.folders().unwrap_or_default();
            let pins = st.pinned().unwrap_or_default();
            let mut pin_meta = HashMap::new();
            for (k, id) in &pins {
                let key = pin_meta_key(*k, id);
                if let Some(m) = st
                    .cache_get_scoped(PIN_META_SCOPE, &key)
                    .and_then(|j| serde_json::from_str::<PinMeta>(&j).ok())
                {
                    pin_meta.insert(key, m);
                }
            }
            // Liste kapakları: ilk şarkıların farklı albüm kapaklarından mozaik.
            let covers: HashMap<i64, String> = playlists
                .iter()
                .map(|p| {
                    let head = st
                        .playlist_head(p.id, super::MOSAIC_SCAN)
                        .unwrap_or_default();
                    (p.id, super::mosaic_art_url(&head, super::card_art_px()))
                })
                .collect();
            let smart = if st.get(keys::SHOW_SMART_PLAYLISTS).unwrap_or(false) {
                super::smart_entries(st, super::card_art_px())
            } else {
                let tracks = st.offline_ready_tracks().unwrap_or_default();
                super::smart_entry(SmartPlaylist::OfflineReady, &tracks, super::CARD_ART_PX)
                    .into_iter()
                    .collect()
            };
            let local_count = st.local_available_count().unwrap_or(0) as usize;
            // Yalnız Android: bağlı bilgisayarların aynadaki listeleri ana kitaplıkta da görünür.
            let lan = if cfg!(target_os = "android") && folder.is_none() {
                super::library::lan_library_entries(st)
            } else {
                Vec::new()
            };
            let folder_name = folder.and_then(|f| super::library::folder_title(&folders, f));
            let folder_parent = folder
                .and_then(|f| folders.iter().find(|x| x.id == f))
                .and_then(|f| f.parent);
            let folder_depth = folder.map_or(0, |f| flowy_store::folder_depth(&folders, f));
            post_pages(move |p| {
                // Kenar çubuğu da yeni sıraya geçer (sayfadan çıkılmış olsa bile).
                if reordered {
                    p.show_list_order(false);
                }
                if seq != p.route_gen {
                    return;
                }
                let Some(ui) = p.ui() else { return };
                let mut cards = library_cards(&LibraryInput {
                    liked: &liked,
                    liked_count,
                    playlists: &playlists,
                    folders: &folders,
                    pins: &pins,
                    pin_meta: &pin_meta,
                    filter,
                    sort,
                    folder,
                    smart: &smart,
                    covers: &covers,
                    local_count: Some(local_count),
                    lan: &lan,
                });
                let l = ui.global::<LibraryState>();
                if folder.is_none() && matches!(filter, LibraryFilter::All | LibraryFilter::Lists) {
                    cards.extend(p.automatic_cards(&pins));
                }
                super::library::append_mixed(&mut cards, mixed);
                l.set_in_folder(folder.is_some());
                l.set_folder_id(folder.map(|f| f.to_string()).unwrap_or_default().into());
                if !ui.global::<crate::Phone>().get_active() {
                    let query = l.get_query().trim().to_lowercase();
                    cards.retain(|c| {
                        c.title.to_lowercase().contains(&query)
                            || c.subtitle.to_lowercase().contains(&query)
                    });
                    if desktop_sort == 0 {
                        cards.sort_by_key(|c| {
                            played
                                .iter()
                                .position(|s| s.kind == c.kind.as_str() && s.key == c.id.as_str())
                                .unwrap_or(usize::MAX)
                        });
                    } else if desktop_sort == 3 {
                        cards.sort_by_key(|c| c.subtitle.to_lowercase());
                    }
                }
                if most_played {
                    cards = super::library::most_played_cards(
                        cards, &playlists, &folders, &pins, &stats,
                    );
                }
                super::library::reverse_if_descending(&mut cards, l.get_sort(), l.get_descending());

                l.set_folder_name(super::ui_text(&folder_name.unwrap_or_default()));
                p.lib_folder_parent = folder_parent;
                l.set_folder_nested(folder_depth > 1);
                l.set_can_add_subfolder(
                    folder.is_some() && folder_depth < flowy_store::MAX_FOLDER_DEPTH,
                );
                l.set_liked_count(liked_count as i32);
                l.set_status(if cards.is_empty() { 3 } else { 1 });
                l.set_items(vec_model(cards));
            });
        });
        true
    }

    /// A profile transfer wrote likes and playlists straight into the store: refresh the
    /// lists, the sidebar and the heart of what is playing (the core re-reads it).
    pub(super) fn after_profile_import(&mut self) {
        self.load_liked();
        self.send(AppCommand::RefreshLiked);
        if self.route == (Page::Playlist, super::LIKED_ROUTE.to_string())
            || self.is_smart_playlist_route()
        {
            self.reload_detail();
        }
        self.reload_library_and_sidebar();
        self.home_library_changed();
    }

    fn is_smart_playlist_route(&self) -> bool {
        self.route.0 == Page::Playlist
            && matches!(
                PlaylistRoute::parse(&self.route.1),
                Some(PlaylistRoute::Smart(_))
            )
    }

    /// Listelerin sırasını güncel dinlenme sayılarıyla yeniler. Sıra yalnız burada (kitaplığa
    /// giriş; pencere ya da uygulama öne gelince) ve açılışta değişir, bakılırken kaymaz.
    /// Sürüklerken dokunulmaz. `library`: açık kitaplık sayfası da yeniden okunur.
    pub fn refresh_list_order(&mut self, library: bool) {
        if self.dragging() {
            return;
        }
        self.store(move |st| match st.pending_source_stats() {
            Ok(Some(order)) => post_pages(move |p| p.apply_list_order(order, library)),
            Ok(None) => {}
            Err(e) => warn(format!("dinlenme sayıları okunamadı: {e:#}")),
        });
    }

    fn dragging(&self) -> bool {
        self.ui()
            .is_none_or(|ui| ui.global::<crate::Drag>().get_active())
    }

    fn once_still(&self, then: impl FnOnce(&mut PagesCtl) + 'static) {
        let Some(ui) = self.ui() else { return };
        let weak = ui.as_weak();
        when_still(
            move || {
                weak.upgrade()
                    .is_some_and(|ui| ui.global::<crate::Drag>().get_active())
            },
            move || with_pages(then),
        );
    }

    /// Yeni sırayı uygular. Okuma sürerken sürükleme başladıysa bitmesini bekler.
    pub(super) fn apply_list_order(&mut self, order: flowy_store::SourceOrder, library: bool) {
        if self.ui().is_none() {
            return;
        }
        if self.dragging() {
            self.once_still(move |p| p.apply_list_order(order, library));
            return;
        }
        self.store(move |st| {
            st.adopt_source_stats(order);
            post_pages(move |p| p.show_list_order(library));
        });
    }

    fn show_list_order(&mut self, library: bool) {
        if self.ui().is_none() {
            return;
        }
        if self.dragging() {
            self.once_still(move |p| p.show_list_order(library));
            return;
        }
        if library && self.route.0 == Page::Library {
            let id = self.route.1.clone();
            self.load_library(&id);
        }
        self.store(|st| {
            let (pinned, lists, folders) = crate::bridge::load_sidebar_with_folders(st);
            post_pages(move |p| {
                if p.dragging() {
                    p.show_list_order(false);
                } else {
                    crate::bridge::with_shell(|sh| sh.set_sidebar(pinned, lists, folders));
                }
            });
        });
    }

    pub(super) fn reload_library_and_sidebar(&mut self) {
        self.send_quiet(AppCommand::ReconcileAutoDownloads);
        // Kitaplık değişti (hesap eşitlemesi dahil): takip edilen uzak listeler de bakılır.
        self.sync_followed_lists(dl_ctl::FollowSync::All);
        if self.route.0 == Page::Library {
            let id = self.route.1.clone();
            self.load_library(&id);
        }
        self.store(|st| {
            let (pinned, lists, folders) = crate::bridge::load_sidebar_with_folders(st);
            post(move |sh| sh.set_sidebar(pinned, lists, folders));
        });
    }

    /// Kitaplık Flowy dışından (yapay zekâ ajanı) değişti: kenar çubuğu, kitaplık ve açık sayfa
    /// yeniden okunur.
    pub fn library_changed_externally(&mut self) {
        self.reload_library_and_sidebar();
        self.reload_detail();
    }

    /// Telefon: bilgisayardaki (ortak hesap) listeler için yeni liste / ad değiştirme kutusu.
    fn account_dialog_confirm(&mut self, ctx: DialogCtx, text: &str) {
        let Some(name) = clean_name(text) else {
            // Boş ad: kutu açık kalır.
            self.dialog = Some(ctx);
            return;
        };
        self.dialog_close();
        let Some(service) = super::devices::service() else {
            return;
        };
        let store = service.receiver().store();
        match ctx {
            DialogCtx::NewAccountPlaylist { add } => {
                match crate::account_edit::create_playlist(store, &name) {
                    Ok(id) => {
                        if !add.is_empty()
                            && let Some(host) = crate::account_edit::home_host(store)
                            && let Err(msg) =
                                crate::account_edit::add_to_playlist(store, &host, &id, &add)
                        {
                            toast_owned(msg);
                        }
                        toast_owned(tf("“{name}” oluşturuldu", &[("name", &name)]));
                        self.lan_changed();
                    }
                    Err(msg) => toast_owned(msg),
                }
            }
            DialogCtx::RenameAccountPlaylist(id) => {
                match crate::account_edit::rename_playlist(store, &id, &name) {
                    Ok(()) => self.lan_changed(),
                    Err(msg) => toast_owned(msg),
                }
            }
            _ => {}
        }
    }

    /// Açık hesap listesinin "…" menüsü: yeniden adlandır, sil.
    /// Açık sayfanın kart menüsündeki türü ve kimliği (başlıktaki "…").
    fn detail_card(&self) -> Option<(&'static str, String)> {
        let (page, id) = &self.route;
        match page {
            Page::Album => Some(("album", id.clone())),
            Page::Playlist => match PlaylistRoute::parse(id)? {
                PlaylistRoute::Local(n) => Some(("local", n.to_string())),
                PlaylistRoute::Liked => Some(("liked", id.clone())),
                PlaylistRoute::Smart(_) => Some(("smart", id.clone())),
                PlaylistRoute::Automatic(_) => Some(("automatic", id.clone())),
                PlaylistRoute::Remote(rid) => Some(("playlist", rid)),
                PlaylistRoute::LocalLibrary | PlaylistRoute::Lan { .. } => None,
            },
            _ => None,
        }
    }

    fn account_list_menu(&mut self, x: f32, y: f32) {
        let Some((_, playlist)) = self.account_playlist_route() else {
            return;
        };
        let entry = |label: &str, action: i32, icon: &str, danger: bool| MenuEntry {
            label: label.into(),
            action,
            enabled: true,
            icon: icon.into(),
            group: i32::from(danger),
            danger,
            ..Default::default()
        };
        let entries = vec![
            entry(t("Yeniden adlandır"), ACCT_LIST_RENAME, "pencil", false),
            entry(t("Listeyi sil"), ACCT_LIST_DELETE, "trash-2", true),
        ];
        self.open_menu(
            MenuCtx::AccountList { playlist },
            t("Bilgisayardaki liste").to_string(),
            entries,
            x,
            y,
        );
    }

    /// Hesap listesini siler: bilgisayara birkaç saniye sonra gider; bu sürede "Geri al" hiç
    /// göndermeden listeyi geri getirir, sonrasında bilgisayardaki yedek durur.
    fn account_delete_list(&mut self, playlist: String) {
        let Some(service) = super::devices::service() else {
            return;
        };
        let store = service.receiver().store().clone();
        match crate::account_edit::delete_playlist(&store, &playlist) {
            Ok(op) => {
                with_shell(|sh| sh.go_back_or(Page::Library, ""));
                self.route_changed();
                self.lan_changed();
                let st = store.clone();
                post(move |sh| {
                    sh.show_undo_toast(t("Liste silindi"), move || {
                        match crate::account_edit::undo_delete_playlist(&st, &op) {
                            crate::account_edit::UndoDelete::Undone => {
                                post_pages(|p| p.lan_changed());
                            }
                            crate::account_edit::UndoDelete::Gone => {
                                post_pages(|p| p.lan_changed());
                                toast(t(
                                    "Silme tamamlandı; liste artık geri getirilemiyor",
                                ));
                            }
                            crate::account_edit::UndoDelete::Sent => {
                                toast(t(
                                    "Silme bilgisayara gönderildi. Geri yüklemek için bilgisayardaki Flowy'de Cihazlar sayfasına bak (az şarkılı yeni listelerin yedeği yoktur)",
                                ));
                            }
                        }
                    });
                });
            }
            Err(msg) => toast_owned(msg),
        }
    }

    /// Menü açılırken `i`. satırın satır oluşturulurken taşınan kimliği; satır o sırada
    /// görünenle uyuşmuyorsa (ya da kimliği yoksa) `None`.
    fn account_row_at(&self, i: usize, track: &Track) -> Option<AccountRow> {
        let (host, playlist) = self.account_playlist_route()?;
        let rows = self.account_rows.as_ref()?;
        if rows.host != host || rows.playlist != playlist {
            return None;
        }
        let (key, uid) = rows.rows.get(i)?;
        (key == &track_key(track)).then_some(())?;
        Some(AccountRow {
            host,
            playlist,
            index: i,
            uid: uid.clone()?,
        })
    }

    /// `acct` hâlâ açık listenin aynı satırı mı (rota, dizin, kimlik)? Değilse kullanıcı
    /// uyarılır ve liste yenilenir.
    fn account_row_valid(&mut self, acct: &AccountRow, track: &Track) -> bool {
        let ok = self
            .account_playlist_route()
            .is_some_and(|(h, p)| h == acct.host && p == acct.playlist)
            && self.account_rows.as_ref().is_some_and(|r| {
                r.rows.get(acct.index).is_some_and(|(k, u)| {
                    k == &track_key(track) && u.as_deref() == Some(acct.uid.as_str())
                })
            });
        if !ok {
            toast_owned(crate::account_edit::row_changed());
            self.lan_changed();
        }
        ok
    }

    /// Çıkarma giden kutusuna yazıldıysa `true`.
    fn account_remove_row(&mut self, acct: &AccountRow, track: &Track) -> bool {
        if !self.account_row_valid(acct, track) {
            return false;
        }
        let Some(service) = self.lan_service() else {
            return false;
        };
        match crate::account_edit::remove_entry(
            service.receiver().store(),
            &acct.playlist,
            &acct.uid,
            track,
        ) {
            Ok(()) => {
                toast(t("Listeden çıkarıldı"));
                self.lan_changed();
                true
            }
            Err(msg) => {
                toast_owned(msg);
                self.lan_changed();
                false
            }
        }
    }

    /// Hesap listesindeki `index`. satırı taşır (`ACCT_MOVE_*`). Hedef satırlar, açık listenin
    /// satırlarıyla birlikte okunan kimliklerdir.
    fn account_move_row(
        &mut self,
        index: usize,
        action: i32,
        acct: Option<AccountRow>,
        menu_track: &Track,
    ) {
        let Some(acct) = acct else {
            toast_owned(crate::account_edit::row_changed());
            self.lan_changed();
            return;
        };
        // The song the menu was opened on is the one that moves: a refreshed view that put
        // another song at this index must not be moved in its place.
        let Some(current) = self
            .lists
            .get("detail")
            .and_then(|r| r.get(index))
            .filter(|t| track_key(t) == track_key(menu_track))
            .cloned()
        else {
            toast_owned(crate::account_edit::row_changed());
            self.lan_changed();
            return;
        };
        if acct.index != index || !self.account_row_valid(&acct, menu_track) {
            return;
        }
        let rows_len = self.lists.get("detail").map_or(0, Vec::len);
        let after = match action {
            ACCT_MOVE_TOP => None,
            ACCT_MOVE_UP if index >= 1 => index.checked_sub(2),
            ACCT_MOVE_DOWN if index + 1 < rows_len => Some(index + 1),
            _ => return,
        };
        self.account_move_after(&acct, &current, after);
    }

    /// Doğrulanmış `acct` satırını `after` dizinindeki satırın ardına (`None`: başa) taşır.
    /// Taşıma giden kutusuna yazıldıysa `true`.
    fn account_move_after(
        &mut self,
        acct: &AccountRow,
        current: &Track,
        after: Option<usize>,
    ) -> bool {
        // Sıralanmış görünümde komşu satır, bilgisayardaki listenin komşusu değildir.
        if !self.detail_sort.is_own_order() {
            toast_owned(crate::account_edit::row_changed());
            return false;
        }
        let Some(service) = self.lan_service() else {
            return false;
        };
        // Komşu satır, aynı kimlik listesinden ve aynı dizinden alınır.
        let neighbour = |i: usize| -> Option<(String, Track)> {
            let track = self.lists.get("detail")?.get(i)?.clone();
            let (key, uid) = self.account_rows.as_ref()?.rows.get(i)?;
            (key == &track_key(&track)).then_some(())?;
            Some((uid.clone()?, track))
        };
        let after = match after.map(neighbour) {
            None => None,
            Some(Some(row)) => Some(row),
            Some(None) => {
                toast_owned(crate::account_edit::row_changed());
                self.lan_changed();
                return false;
            }
        };
        match crate::account_edit::move_entry(
            service.receiver().store(),
            &acct.playlist,
            (&acct.uid, current),
            after.as_ref().map(|(u, t)| (u.as_str(), t)),
        ) {
            Ok(()) => {
                self.lan_changed();
                true
            }
            Err(msg) => {
                toast_owned(msg);
                self.lan_changed();
                false
            }
        }
    }

    fn new_playlist_dialog(&mut self, add: Vec<Track>) {
        self.open_dialog(
            DialogCtx::NewPlaylist { add },
            t("Yeni çalma listesi"),
            "",
            true,
            "",
            t("Oluştur"),
            false,
        );
    }

    /// Kuyruğu liste olarak kaydet: ad sorulur (varsayılan "Kuyruk – <tarih>"), liste kuyruktaki
    /// şarkılarla oluşur.
    pub(crate) fn queue_list_dialog(&mut self, tracks: Vec<Track>) {
        let (d, m, y) = today();
        let name = crate::queue_tools::list_name(d, m, y);
        self.open_dialog(
            DialogCtx::NewPlaylist { add: tracks },
            t("Kuyruğu liste olarak kaydet"),
            "",
            true,
            &name,
            t("Oluştur"),
            false,
        );
    }

    fn playlist_from_liked(&mut self) {
        let (d, m, y) = today();
        let name = liked_playlist_name(d, m, y);
        self.store(move |st| {
            let liked = match st.liked() {
                Ok(l) => l,
                Err(e) => {
                    warn(format!("beğenilenler okunamadı: {e:#}"));
                    toast(t("Beğenilenler okunamadı"));
                    return;
                }
            };
            if liked.is_empty() {
                toast(t("Henüz beğendiğin şarkı yok"));
                return;
            }
            let res = st
                .create_playlist(&name, None)
                .and_then(|id| st.add_to_playlist(id, &liked).map(|_| id));
            match res {
                Ok(_) => {
                    toast_owned(tf("“{name}” oluşturuldu", &[("name", &name)]));
                    post_pages(|p| p.reload_library_and_sidebar());
                }
                Err(e) => {
                    warn(format!("liste oluşturulamadı: {e:#}"));
                    toast(t("Liste oluşturulamadı"));
                }
            }
        });
    }

    // --- Detay (albüm, sanatçı, liste) ---

    fn cached_detail(&self, key: &(Page, String)) -> Option<DetailVm> {
        self.detail_cache
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
    }

    /// Bu sayfanın içeriği şu an ekranda mı (yeniden yüklenirse yerinde tazelenir).
    fn detail_is_shown(&self, page: Page, id: &str) -> bool {
        self.detail_shown
            .as_ref()
            .is_some_and(|(p, i)| *p == page && i == id)
            && self
                .ui()
                .is_some_and(|ui| ui.global::<DetailState>().get_status() == 1)
    }

    /// Sayfayı yükler. Aynı sayfa zaten ekrandaysa eski içerik (kaydırma, sıralama, arama ve
    /// seçimiyle) yeni veri gelene kadar kalır ve `show_detail` onu yerinde günceller.
    fn load_detail(&mut self, page: Page, id: &str) {
        if !self.detail_is_shown(page, id) {
            self.reset_detail(page, id);
        }
        if page == Page::Artist {
            self.artist_load();
        }
        let key = (page, id.to_string());
        let seq = self.route_gen;
        if !matches!(
            PlaylistRoute::parse(id),
            Some(PlaylistRoute::Smart(_) | PlaylistRoute::Automatic(_))
        ) && let Some(vm) = self.cached_detail(&key)
        {
            self.show_detail(page, id, vm);
            return;
        }
        self.fetch_detail(seq, page, id);
    }

    /// Başka bir sayfa açılıyor: öncekinden kalan her şey temizlenir.
    fn reset_detail(&mut self, page: Page, id: &str) {
        self.account_detail = false;
        self.lists.remove("detail");
        let Some(ui) = self.ui() else { return };
        let d = ui.global::<DetailState>();
        self.detail_shown = None;
        d.set_open_seq(d.get_open_seq().wrapping_add(1));
        let kind = match page {
            Page::Album => "album",
            Page::Artist => "artist",
            _ if id == super::LIKED_ROUTE => "liked",
            _ if matches!(PlaylistRoute::parse(id), Some(PlaylistRoute::LocalLibrary)) => {
                "locallib"
            }
            _ if matches!(PlaylistRoute::parse(id), Some(PlaylistRoute::Smart(_))) => "smart",
            _ if matches!(PlaylistRoute::parse(id), Some(PlaylistRoute::Automatic(_))) => {
                "automatic"
            }
            _ if matches!(PlaylistRoute::parse(id), Some(PlaylistRoute::Lan { .. })) => "lanhost",
            _ => "playlist",
        };
        d.set_kind(kind.into());
        d.set_message(SharedString::new());
        d.set_automatic_status(SharedString::new());
        d.set_account_edit(false);
        d.set_filter_open(false);
        d.set_filter_query(SharedString::new());
        self.detail_sort = PlaylistSort::default();
        self.unsorted_detail = None;
        self.lan_view = None;
        d.set_sort_field(0);
        d.set_sort_descending(false);
        d.set_has_art(false);
        self.clear_dl_target();
        d.set_tint(slint::Color::from_argb_u8(0, 0, 0, 0));
        d.set_local(false);
        d.set_taste_off(false);
        d.set_selectable(false);
        d.set_reorderable(false);
        self.hide_resume_chip();
        self.local_view = None;
        self.account_rows = None;
        self.edit_reset();
        self.enrich_reset();
        self.clear_playlist_selection();
        d.set_can_pin(false);
        d.set_pinned(false);
        self.detail_pin = None;
        self.detail_meta = None;
        self.detail_art_url.clear();
        self.detail_art_req = Default::default();
        d.set_status(0);
        d.set_title(SharedString::new());
        d.set_subtitle(SharedString::new());
        d.set_meta(SharedString::new());
        d.set_tracks(vec_model(Vec::new()));
        d.set_shelves(vec_model(Vec::new()));
        self.artist_stats = ArtistStatsVm::default();
        d.set_audience(vec_model(Vec::new()));
        d.set_personal(vec_model(Vec::new()));
    }

    fn fetch_detail(&mut self, seq: u64, page: Page, id: &str) {
        if page == Page::Artist {
            self.artist_fetch(seq, id);
            return;
        }
        if page == Page::Playlist {
            match PlaylistRoute::parse(id) {
                Some(PlaylistRoute::Liked) => {
                    self.store(move |st| {
                        let res = super::library::liked_for_ui(st);
                        post_pages(move |p| match res {
                            Ok(t) => {
                                // Beğenilenlerin kapağı arayüzdeki kalp karosu.
                                let mut vm = local_vm(
                                    crate::i18n::t("Çalma listesi"),
                                    crate::i18n::t("Beğenilen şarkılar"),
                                    t,
                                );
                                vm.art_url = String::new();
                                p.detail_loaded(seq, page, vm);
                            }
                            Err(e) => p.detail_failed(seq, &format!("{e:#}")),
                        });
                    });
                    return;
                }
                Some(PlaylistRoute::Automatic(_)) => {
                    self.load_automatic();
                    if self.automatic_view(id).is_some() {
                        self.show_automatic();
                    }
                    return;
                }
                Some(PlaylistRoute::Smart(playlist)) => {
                    self.store(move |st| {
                        let res = playlist.tracks(st);
                        post_pages(move |p| match res {
                            Ok(tracks) => {
                                let title = playlist.display_title();
                                let mut vm =
                                    local_vm(crate::i18n::t("Akıllı liste"), title, tracks);
                                vm.subtitle = playlist.description().to_string();
                                p.detail_loaded(seq, page, vm);
                            }
                            Err(e) => p.detail_failed(seq, &format!("{e:#}")),
                        });
                    });
                    return;
                }
                Some(PlaylistRoute::Local(n)) => {
                    self.store(move |st| {
                        let name = st
                            .playlists()
                            .ok()
                            .and_then(|v| v.into_iter().find(|p| p.id == n))
                            .map(|p| p.name);
                        let res = st.playlist_entries(n);
                        let sort = st.get(&sort_setting(n)).unwrap_or_default();
                        post_pages(move |p| match (name, res) {
                            (Some(name), Ok(entries))
                                if seq == p.route_gen && p.local_playlist_id() == Some(n) =>
                            {
                                let held = p.selected_ids();
                                // Tazelemede ekrandaki sıralama geçerlidir (kaydı sırada olabilir).
                                let sort = p.local_view.as_ref().map_or(sort, |v| v.sort);
                                p.local_view = Some(LocalPlaylistView {
                                    name,
                                    entries,
                                    sort,
                                    rows: Vec::new(),
                                });
                                p.show_local_playlist();
                                p.restore_selected(held);
                                p.load_resume_chip(n);
                            }
                            (Some(_), Ok(_)) => {}
                            (None, _) => p.detail_gone(seq, "Bu liste artık yok."),
                            (_, Err(e)) => p.detail_failed(seq, &format!("{e:#}")),
                        });
                    });
                    return;
                }
                Some(PlaylistRoute::LocalLibrary) => {
                    self.load_local_library(seq);
                    return;
                }
                Some(PlaylistRoute::Lan { host, view }) => {
                    self.load_lan_page(seq, host, view);
                    return;
                }
                Some(PlaylistRoute::Remote(_)) => {}
                None => {
                    self.detail_failed(seq, "Geçersiz liste");
                    return;
                }
            }
        }
        // İndirilmiş albüm / uzak liste: şarkı listesi yerel kayıttan gelir; çevrimdışıyken
        // (ya da ağ hazır değilken) ağa hiç gidilmez, ağ hatasında da yerel liste açılır.
        let dl_kind = match (page, PlaylistRoute::parse(id)) {
            (Page::Album, _) => Some(CollectionKind::Album),
            (Page::Playlist, Some(PlaylistRoute::Remote(_))) => Some(CollectionKind::Playlist),
            _ => None,
        };
        if let Some(kind) = dl_kind {
            let id = id.to_string();
            self.store(move |st| {
                let local = st.download_collection_detail(kind, &id);
                post_pages(move |p| p.load_detail_net(seq, page, id, local));
            });
            return;
        }
        self.load_detail_net(seq, page, id.to_string(), None);
    }

    /// Ağdan yükleme; `local` indirilmiş koleksiyonun yerel kaydıdır (varsa).
    fn load_detail_net(
        &mut self,
        seq: u64,
        page: Page,
        id: String,
        local: Option<(String, Vec<Track>)>,
    ) {
        if seq != self.route_gen || self.route.0 != page {
            return;
        }
        let eyebrow = if page == Page::Album {
            t("Albüm")
        } else {
            t("Çalma listesi")
        };
        // Tazelemede ekrandaki tam liste, yalnız indirilenlerden kurulan alt kümeyle değişmez.
        let refresh = self.detail_is_shown(page, &id);
        // Görünüm modeli Send değil: iş parçacığına ham kayıt gider, model UI'da kurulur.
        let fallback = local.filter(|(_, t)| !t.is_empty());
        if let Some((title, t)) = fallback.clone() {
            let plan = detail_plan(self.dl.offline, self.meta.is_some(), self.detail_net_down);
            if plan != DetailPlan::Net {
                // Çevrimdışı bilinen ya da olası: yerel liste hemen açılır, ağ hatası beklenmez.
                // Ağ hazır değilse `set_meta` gelince tam sayfa yüklenir (yalnız indirilen alt
                // küme kalıcı olmasın); ağ hazırsa yanıt gelince tam görünümle değişir.
                self.detail_waiting = self.meta.is_none();
                if !refresh {
                    self.detail_loaded(seq, page, local_vm(eyebrow, &title, t));
                }
                if plan == DetailPlan::LocalOnly {
                    return;
                }
            } else if !refresh {
                // Durum henüz bilinmiyor (taze çevrimdışı açılış olabilir): ağ kısa sürede
                // yanıt vermezse yerel liste açılır, yanıt gelince tam görünüm onu değiştirir.
                slint::Timer::single_shot(DETAIL_LOCAL_AFTER, move || {
                    with_pages(|p| {
                        if p.route_gen == seq && p.route.0 == page && p.detail_net_done != seq {
                            p.detail_loaded(seq, page, local_vm(eyebrow, &title, t));
                        }
                    });
                });
            }
        }
        let Some(meta) = self.meta.clone() else {
            // Ağ hazır değil: set_meta geldiğinde yeniden denenir.
            self.detail_waiting = true;
            if self.meta_failed
                && !refresh
                && let Some(ui) = self.ui()
            {
                let d = ui.global::<DetailState>();
                d.set_status(2);
                d.set_message(
                    t("Müzik servisi başlatılamadı. İnternet bağlantını kontrol edip yeniden dene.")
                        .into(),
                );
            }
            return;
        };
        self.detail_waiting = false;
        let account = self.home_account_gen;
        let fallback = fallback.filter(|_| !refresh);
        meta.clone().spawn(async move {
            // Görünüm modeli (slint türleri, Send değil) UI iş parçacığında kurulur.
            let (yt, key) = (meta.yt.clone(), id.clone());
            let res: Result<RawDetail, String> = guarded(async move {
                match page {
                    Page::Album => yt.album(&key).await.map(RawDetail::Album),
                    Page::Artist => yt.artist(&key).await.map(RawDetail::Artist),
                    _ => yt.playlist(&key).await.map(RawDetail::Playlist),
                }
            })
            .await
            .map_err(|e| e.to_string());
            post_pages(move |p| p.detail_response(account, seq, page, id, res, fallback));
        });
    }

    /// Ayrıntı isteğinin yanıtı. `account`: istek başlarkenki hesap nesli; `local`: ağ
    /// hatasında açılacak indirilmiş kayıt.
    fn detail_response(
        &mut self,
        account: u64,
        seq: u64,
        page: Page,
        id: String,
        res: Result<RawDetail, String>,
        local: Option<(String, Vec<Track>)>,
    ) {
        // Önceki hesapla istenen liste önbelleğe de ekrana da girmez (açıksa yeniden istendi).
        if page == Page::Playlist && account != self.home_account_gen {
            return;
        }
        match res {
            Ok(raw) => self.detail_arrived(seq, page, id, raw),
            Err(e) => {
                self.detail_net_settled(seq, true);
                match local {
                    Some((title, tracks)) => {
                        let eyebrow = if page == Page::Album {
                            t("Albüm")
                        } else {
                            t("Çalma listesi")
                        };
                        self.detail_loaded(seq, page, local_vm(eyebrow, &title, tracks));
                    }
                    None => self.detail_failed(seq, &e),
                }
                if seq == self.route_gen && page == Page::Artist {
                    self.artist_note(true);
                }
            }
        }
    }

    /// Ağ yanıt verdi ya da vermedi. Önceki ziyaretin geç yanıtı sayılmaz.
    fn detail_net_settled(&mut self, seq: u64, down: bool) {
        if seq == self.route_gen {
            self.detail_net_done = seq;
            self.detail_net_down = down;
        }
    }

    fn detail_arrived(&mut self, seq: u64, page: Page, id: String, raw: RawDetail) {
        self.detail_net_settled(seq, false);
        if let RawDetail::Artist(a) = &raw {
            self.artist_save(a, seq);
        }
        let vm = match &raw {
            RawDetail::Album(a) => album_vm(a),
            RawDetail::Artist(a) => artist_vm(a),
            RawDetail::Playlist(x) => playlist_vm(x),
        };
        self.detail_cache.retain(|(k, _)| *k != (page, id.clone()));
        self.detail_cache
            .push_back(((page, id.clone()), vm.clone()));
        if self.detail_cache.len() > DETAIL_CACHE {
            self.detail_cache.pop_front();
        }
        // A downloaded album / list follows its list: what it gained since is
        // downloaded too (the core ignores lists that were never downloaded).
        if matches!(page, Page::Album | Page::Playlist) {
            let kind = if page == Page::Album {
                CollectionKind::Album
            } else {
                CollectionKind::Playlist
            };
            // An album page holds the whole album; a list page may stop at a
            // page limit, so it can only add songs.
            self.send_quiet(AppCommand::SyncCollectionDownload {
                kind,
                id,
                tracks: vm.tracks.clone(),
                complete: page == Page::Album,
            });
        }
        self.detail_loaded(seq, page, vm);
    }

    fn detail_failed(&mut self, seq: u64, err: &str) {
        if seq == self.route_gen && self.detail_is_shown(self.route.0, &self.route.1) {
            // Tazeleme başarısız: ekrandaki liste kalır.
            warn(format!("sayfa tazelenemedi: {err}"));
            return;
        }
        self.detail_gone(seq, err);
    }

    /// Sayfa gösterilemez (yüklenemedi ya da listesi artık yok).
    fn detail_gone(&mut self, seq: u64, err: &str) {
        if seq != self.route_gen {
            return;
        }
        warn(format!("sayfa yüklenemedi: {err}"));
        self.detail_shown = None;
        // Geç gelen bir sıralama seçimi giden listeyi ekrana geri getiremesin.
        self.local_view = None;
        self.lan_view = None;
        self.account_rows = None;
        self.unsorted_detail = None;
        let Some(ui) = self.ui() else { return };
        let d = ui.global::<DetailState>();
        d.set_status(2);
        d.set_message(t("Bu sayfa yüklenemedi. Bağlantını kontrol edip yeniden dene.").into());
    }

    fn detail_loaded(&mut self, seq: u64, page: Page, vm: DetailVm) {
        if seq != self.route_gen || self.route.0 != page {
            return;
        }
        let id = self.route.1.clone();
        self.show_detail(page, &id, vm);
    }

    /// Sanatçı sayfası ziyareti kenar çubuğundaki otomatik sanatçılara girer. Gizli oturumda
    /// ve her sayfa açılışında yalnız bir kez sayılır.
    fn record_artist_visit(&mut self, id: &str, name: &str, art_url: &str) {
        if self.visit_gen == self.page_gen {
            return;
        }
        self.visit_gen = self.page_gen;
        let private = self
            .ui()
            .is_some_and(|ui| ui.global::<SettingsState>().get_private_session());
        if private || id.is_empty() {
            return;
        }
        let (id, name, art) = (id.to_string(), name.to_string(), art_url.to_string());
        self.store(move |st| {
            if let Err(e) = super::sidebar_artists::visit(st, &id, &name, &art) {
                warn(format!("sanatçı ziyareti yazılamadı: {e:#}"));
                return;
            }
            post_pages(|p| p.reload_library_and_sidebar());
        });
    }

    fn show_detail(&mut self, page: Page, id: &str, mut vm: DetailVm) {
        if page == Page::Album || (page == Page::Playlist && id == super::LIKED_ROUTE) {
            self.unsorted_detail = Some(vm.clone());
            let entries = vm
                .tracks
                .iter()
                .enumerate()
                .map(|(i, track)| PlaylistEntry {
                    position: i as i64,
                    track: track.clone(),
                    added_at: None,
                    entry_uid: None,
                })
                .collect::<Vec<_>>();
            vm.tracks = sorted_entries(&entries, self.detail_sort)
                .into_iter()
                .map(|e| e.track.clone())
                .collect();
        }
        let Some(ui) = self.ui() else { return };
        let d = ui.global::<DetailState>();
        let refresh = self.detail_is_shown(page, id);
        let held = self.selected_ids();
        let route = PlaylistRoute::parse(id);
        let local = matches!(route, Some(PlaylistRoute::Local(_))) && page == Page::Playlist;
        let mut rows: Vec<TrackRow> = vm
            .tracks
            .iter()
            .enumerate()
            .map(|(i, t)| track_row(t, i + 1, self.is_hearted(&track_key(t))))
            .collect();
        self.decorate_rows(&mut rows);
        self.mark_unavailable(&mut rows, &vm.tracks);
        for (row, added) in rows.iter_mut().zip(std::mem::take(&mut self.detail_added)) {
            row.added = added.into();
        }
        // Yerel liste için `show_local_playlist` eklenme zamanlarından kendisi doldurur.
        self.detail_recency = match (page, &route) {
            (Page::Playlist, Some(PlaylistRoute::Liked)) => {
                super::playlist::listed_recency(&vm.tracks, true)
            }
            // YouTube listesi eklenme sırasıyla gelir, yeni eklenen sonda; "LM" (Beğenilen
            // Müzik) tersine, en yeni başta.
            (Page::Playlist, Some(PlaylistRoute::Remote(rid))) => {
                super::playlist::listed_recency(&vm.tracks, rid == "LM")
            }
            _ => HashMap::new(),
        };
        self.detail_source = Some(match page {
            Page::Album => QueueSource::Album(id.to_string()),
            Page::Artist => QueueSource::Artist(id.to_string()),
            _ => route
                .as_ref()
                .map(PlaylistRoute::source)
                .unwrap_or(QueueSource::Playlist(id.to_string())),
        });
        // Sabitleme: albüm, sanatçı, yerel liste (uzak listeler sabitlenmez).
        let pin_kind = match (page, &route) {
            (Page::Album, _) => Some((PinKind::Album, id.to_string())),
            (Page::Artist, _) => Some((PinKind::Artist, id.to_string())),
            (Page::Playlist, Some(PlaylistRoute::Automatic(r))) if r.period.is_none() => {
                Some((PinKind::Automatic, id.to_string()))
            }
            (Page::Playlist, Some(PlaylistRoute::Local(n))) => {
                Some((PinKind::Playlist, n.to_string()))
            }
            // Beğenilenler kenar çubuğunda hep ilk satırdır: sabitlenmez.
            _ => None,
        };
        let meta = PinMeta {
            title: vm.title.clone(),
            subtitle: if vm.subtitle.is_empty() {
                vm.eyebrow.clone()
            } else {
                vm.subtitle.clone()
            },
            art_url: if matches!(route, Some(PlaylistRoute::Automatic(_))) {
                vm.art_url.clone()
            } else {
                vm.tracks
                    .first()
                    .and_then(|t| t.best_thumbnail(super::card_art_px()))
                    .map(|t| t.url.clone())
                    .filter(|_| page != Page::Artist)
                    .unwrap_or_default()
            },
        };
        self.detail_pin = pin_kind.map(|(k, key)| (k, key, meta.clone()));
        self.detail_meta = Some(meta);
        if let Some((k, key, _)) = &self.detail_pin {
            let (k, key, seq) = (*k, key.clone(), self.route_gen);
            self.store(move |st| {
                let pinned = st
                    .pinned()
                    .unwrap_or_default()
                    .iter()
                    .any(|(pk, pkey)| *pk == k && *pkey == key);
                post_pages(move |p| {
                    if seq == p.route_gen
                        && let Some(ui) = p.ui()
                    {
                        ui.global::<DetailState>().set_pinned(pinned);
                    }
                });
            });
        }
        d.set_can_pin(self.detail_pin.is_some());
        d.set_local(local);
        if let (true, Some(PlaylistRoute::Local(n))) = (local, &route) {
            self.refresh_taste_badge(*n);
        }
        d.set_selectable(
            (page == Page::Album || page == Page::Playlist)
                && !matches!(
                    &route,
                    Some(
                        PlaylistRoute::Smart(_)
                            | PlaylistRoute::Automatic(_)
                            | PlaylistRoute::LocalLibrary
                    )
                ),
        );
        d.set_can_radio(page == Page::Artist && !vm.tracks.is_empty());
        let artist_title = vm.title.clone();
        d.set_eyebrow(vm.eyebrow.into());
        d.set_title(super::ui_text(&vm.title));
        d.set_subtitle(super::ui_text(&vm.subtitle));
        d.set_meta(vm.meta.into());
        d.set_artist_id(vm.artist_id.into());
        d.set_has_album(vm.tracks.iter().any(|t| t.album.is_some()));
        d.set_has_added(rows.iter().any(|r| !r.added.is_empty()));
        d.set_has_plays(vm.tracks.iter().any(|t| t.view_count.is_some()));
        if page == Page::Artist {
            self.artist_shown(
                &vm.title,
                Discography::from_shelves(&vm.albums, &vm.singles),
                refresh.then_some(vm.artist_subscribers),
            );
        }
        let tracks = d.get_tracks();
        if !refresh || super::row_sync::sync_tracks(&tracks, rows.clone()).is_none() {
            d.set_tracks(vec_model(rows));
        }
        if !refresh || !same_shelves(&d.get_shelves(), &vm.shelves) {
            d.set_shelves(shelves_model(vm.shelves));
        }
        d.set_status(1);
        self.detail_shown = Some((page, id.to_string()));
        self.account_detail =
            page == Page::Playlist && matches!(route, Some(PlaylistRoute::Remote(_)));
        if page == Page::Artist && !refresh {
            self.record_artist_visit(id, &artist_title, &vm.art_url);
            let top_titles: Vec<String> = vm.tracks.iter().map(|t| t.title.clone()).collect();
            self.start_artist_stats(id, artist_title, vm.artist_subscribers, top_titles);
        }
        self.lists.insert("detail", vm.tracks);
        self.add_refresh_marks();
        self.restore_selected(held);
        self.set_dl_target(page, id, &vm.title);
        self.sync_source_active();
        let hero = super::artist_hero_art(&vm.artist_thumbs, self.phone_art);
        let disco = ui.global::<crate::DiscoState>();
        let (was_wide, wide) = (disco.get_hero(), hero.is_some());
        let want = if let Some(hero) = hero {
            hero
        } else if self.phone_art && page != Page::Artist {
            super::phone_detail_art(&vm.art_url)
        } else {
            (vm.art_url.clone(), LARGE_ART_PX)
        };
        // Sanatçıda geniş görsel daha önce alınamamış (kare resme düşülmüş) ya da yeni bilgide
        // eklenmiş, kaldırılmış olabilir; aynıysa görsel ya ekranda ya yoldadır.
        if refresh
            && self.detail_art_url == vm.art_url
            && (page != Page::Artist || (wide == was_wide && want == self.detail_art_req))
        {
            return;
        }
        // Tazelemede kapak değiştiyse yenisi gelene kadar eskisi kalır; kare resim geniş
        // başlığa, geniş görsel yuvarlak resme konmaz.
        if wide != was_wide {
            d.set_has_art(false);
        }
        self.detail_art_url = vm.art_url.clone();
        disco.set_hero(wide);
        if vm.art_url.is_empty() {
            d.set_has_art(false);
            self.detail_art_req = Default::default();
            return;
        }
        self.detail_art_req = want;
        self.request_detail_art();
    }

    // --- Sanatçı dinleyici sayıları ---

    fn publish_artist_stats(&self) {
        let Some(ui) = self.ui() else { return };
        let model = |chips: Vec<ChipVm>| {
            vec_model(
                chips
                    .into_iter()
                    .map(|c| StatChip {
                        label: c.label.into(),
                        loading: c.value.is_none(),
                        value: c.value.unwrap_or_default().into(),
                    })
                    .collect(),
            )
        };
        let (audience, personal) = self.artist_stats.chips();
        let d = ui.global::<DetailState>();
        d.set_audience(model(audience));
        d.set_personal(model(personal));
        ui.global::<crate::DiscoState>()
            .set_audience_line(self.artist_stats.header_line().into());
    }

    fn artist_stats_current(&self, seq: u64) -> bool {
        seq == self.page_gen && self.route.0 == Page::Artist
    }

    /// Sayfa çizildikten sonra: yerel sayılar ve önbellek Store iş parçacığında, ağ sayıları
    /// arka planda. Hiçbiri sayfayı beklemez; çevrimdışıyken ağa gidilmez ("—").
    fn start_artist_stats(
        &mut self,
        channel_id: &str,
        name: String,
        subscribers: Option<u64>,
        top_titles: Vec<String>,
    ) {
        let seq = self.page_gen;
        self.artist_stats = ArtistStatsVm {
            youtube_subscribers: subscribers,
            ..Default::default()
        };
        // The Spotify lookup is optional (Settings → Bağlantılar), on by default.
        let spotify_on = self
            .ui()
            .is_none_or(|ui| ui.global::<SettingsState>().get_spotify_listeners());
        if !spotify_on {
            self.artist_stats.spotify = Some(None);
        }
        self.publish_artist_stats();
        // No third-party request while offline or in a private session.
        let private = self
            .ui()
            .is_some_and(|ui| ui.global::<SettingsState>().get_private_session());
        let offline = private || self.handle.as_ref().is_some_and(|h| h.known_offline());
        let id = channel_id.to_string();
        let permit = counter::permit();
        self.store(move |st| {
            let personal = st
                .artist_listening_stats(
                    flowy_ytmusic::PROVIDER_ID,
                    &id,
                    &name,
                    flowy_store::local_utc_offset_min(),
                )
                .unwrap_or_default();
            let cached = |key: String| cached_count(st.cache_get(&key));
            let spotify = if spotify_on {
                cached(spotify_cache_key(&id))
            } else {
                Some(None)
            };
            let youtube_monthly = cached(youtube_monthly_cache_key(&id));
            // The Flowy counter is only contacted after the user agreed.
            let flowy = if permit.is_some() {
                cached(flowy_cache_key(&id))
            } else {
                Some(None)
            };
            post_pages(move |p| {
                p.artist_stats_loaded(
                    seq,
                    id,
                    name,
                    top_titles,
                    personal,
                    (spotify, youtube_monthly, flowy),
                    spotify_on,
                    offline,
                    permit,
                )
            });
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn artist_stats_loaded(
        &mut self,
        seq: u64,
        id: String,
        name: String,
        top_titles: Vec<String>,
        personal: flowy_store::ArtistListeningStats,
        cached: CachedAudience,
        spotify_on: bool,
        offline: bool,
        permit: Option<CounterPermit>,
    ) {
        let (spotify, youtube_monthly, flowy) = cached;
        if !self.artist_stats_current(seq) {
            return;
        }
        self.artist_stats.personal = Some(personal);
        self.artist_stats.spotify = spotify;
        self.artist_stats.youtube_monthly = youtube_monthly;
        let permit = permit.filter(|p| p.is_current() && counter::is_channel_id(&id));
        self.artist_stats.flowy_month = if permit.is_some() { flowy } else { Some(None) };
        let meta = self.meta.clone().filter(|_| !offline);
        let Some(meta) = meta else {
            self.artist_stats.spotify.get_or_insert(None);
            self.artist_stats.youtube_monthly.get_or_insert(None);
            self.artist_stats.flowy_month.get_or_insert(None);
            self.publish_artist_stats();
            return;
        };
        self.publish_artist_stats();
        let (ask_spotify, ask_youtube) = audience_requests(
            spotify_on,
            self.artist_stats.spotify,
            self.artist_stats.youtube_monthly,
        );
        if ask_spotify {
            let id = id.clone();
            meta.spawn(async move {
                let res = tokio::time::timeout(
                    SPOTIFY_LOOKUP_TIMEOUT,
                    flowy_import::artist_stats::spotify_monthly_listeners(&name, &id, &top_titles),
                )
                .await
                .map_err(|_| ())
                .and_then(|r| r.map_err(|_| ()));
                post_pages(move |p| p.artist_stat_fetched(seq, &id, StatKind::Spotify, res.ok()));
            });
        }
        if ask_youtube {
            let id = id.clone();
            let yt = meta.yt.clone();
            meta.spawn(async move {
                let res = tokio::time::timeout(YT_MONTHLY_TIMEOUT, yt.artist_monthly_audience(&id))
                    .await
                    .map_err(|_| ())
                    .and_then(|r| r.map_err(|_| ()));
                post_pages(move |p| {
                    p.artist_stat_fetched(seq, &id, StatKind::YoutubeMonthly, res.ok());
                });
            });
        }
        if self.artist_stats.flowy_month.is_none()
            && let Some(permit) = permit
        {
            meta.spawn(async move {
                let res = counter::month_count(&permit, &id).await;
                post_pages(move |p| {
                    if permit.is_current() {
                        p.artist_stat_fetched(seq, &id, StatKind::Flowy, res.ok());
                    }
                });
            });
        }
    }

    /// `result`: `None` = request failed (not cached), `Some(None)` = no trustworthy number.
    fn artist_stat_fetched(
        &mut self,
        seq: u64,
        id: &str,
        kind: StatKind,
        result: Option<Option<u64>>,
    ) {
        if let Some(count) = result {
            let (key, ttl) = kind.cache(id);
            let value = count.map_or_else(|| "-".to_string(), |n| n.to_string());
            self.store(move |st| {
                let _ = st.cache_put(&key, &value, ttl);
            });
        }
        if !self.artist_stats_current(seq) {
            return;
        }
        let slot = match kind {
            StatKind::Spotify => &mut self.artist_stats.spotify,
            StatKind::YoutubeMonthly => &mut self.artist_stats.youtube_monthly,
            StatKind::Flowy => &mut self.artist_stats.flowy_month,
        };
        *slot = Some(result.flatten());
        self.publish_artist_stats();
    }

    /// Detay sayfası şu an çalan kaynağı mı gösteriyor: "Çal" düğmesi duraklat/devam olur.
    fn sync_source_active(&self) {
        let Some(ui) = self.ui() else { return };
        let detail = matches!(self.route.0, Page::Album | Page::Artist | Page::Playlist);
        let active = detail
            && super::settings::play_all_action(
                self.detail_source.as_ref(),
                self.now_source.as_ref(),
                self.now_state,
            ) == super::settings::PlayAll::Toggle;
        let d = ui.global::<DetailState>();
        if d.get_source_active() != active {
            d.set_source_active(active);
        }
    }

    /// Büyük "Çal" düğmesi: sayfanın kaynağı zaten çalıyorsa duraklatır/sürdürür, yoksa baştan çalar.
    fn play_all(&mut self) {
        let detail = matches!(self.route.0, Page::Album | Page::Artist | Page::Playlist);
        if detail
            && super::settings::play_all_action(
                self.detail_source.as_ref(),
                self.now_source.as_ref(),
                self.now_state,
            ) == super::settings::PlayAll::Toggle
        {
            self.send(AppCommand::TogglePlay);
            return;
        }
        self.play_list("detail", 0, None);
    }

    /// Satırdaki oynat düğmesi: çalan şarkının satırıysa duraklatır/sürdürür.
    fn play_row(&mut self, list: &str, index: usize) {
        // Bulunamayan yerel dosya: sessizce başarısız olmak yerine nedenini söyler.
        if self
            .lists
            .get(list)
            .and_then(|t| t.get(index))
            .is_some_and(|t| self.is_unavailable(t))
        {
            self.explain_unavailable();
            return;
        }
        let row_key = self
            .lists
            .get(list)
            .and_then(|t| t.get(index))
            .map(track_key);
        let playing_row = row_key.is_some_and(|k| !self.now_key.is_empty() && k == self.now_key);
        self.note_search_touch(list);
        if playing_row && self.now_state != PlaybackState::Stopped {
            self.send(AppCommand::TogglePlay);
            return;
        }
        if list == "search"
            && let Some(t) = self.lists.get(list).and_then(|l| l.get(index))
        {
            self.remember_song(&self.shown_search_query(), t);
        }
        self.play_list(list, index, None);
    }

    fn play_list(&mut self, list: &str, index: usize, shuffle: Option<bool>) {
        if list == RELEASE_LIST {
            self.play_release_row(index);
            return;
        }
        let Some(mut tracks) = self.lists.get(list).cloned() else {
            return;
        };
        if tracks.is_empty() || index >= tracks.len() {
            return;
        }
        // Bulunamayan yerel dosyalar kuyruğa girmez; başlangıç satırı sonraki çalınabilire kayar.
        let mut index = index;
        if tracks.iter().any(|t| self.is_unavailable(t)) {
            let kept_before = tracks[..index]
                .iter()
                .filter(|t| !self.is_unavailable(t))
                .count();
            tracks.retain(|t| !self.is_unavailable(t));
            if tracks.is_empty() {
                self.explain_unavailable();
                return;
            }
            index = kept_before.min(tracks.len() - 1);
        }
        let source = match list {
            LIKED_LIST => QueueSource::Artist(self.route.1.clone()),
            "detail" => self.detail_source.clone().unwrap_or(QueueSource::Single),
            _ => QueueSource::Search,
        };
        // Sanatçı profilinden (şarkıları ya da beğenilenleri) başlatılan çalma sanatçınındır.
        if list == "detail" || list == LIKED_LIST {
            let meta = self.detail_meta.clone();
            self.record_played(&source, meta.as_ref());
        }
        let mut cmds = play_context_commands(tracks, index, source, shuffle);
        if list == "detail" && !self.detail_recency.is_empty() {
            let at = cmds.len() - 1;
            cmds.insert(at, AppCommand::PlayRecency(self.detail_recency.clone()));
        }
        for cmd in cmds {
            self.send(cmd);
        }
    }

    /// Albüm, sanatçı ya da listeden çalma isteniyor: adı ve kapağı çekirdeğe verilir. Satırı ve
    /// zamanını çekirdek, o bağlamı çalınabilir bulup kabul edince yazar (gizli oturumda yazmaz);
    /// vazgeçilen ya da boş çıkan seçim iz bırakmaz.
    pub(super) fn record_played(&mut self, source: &QueueSource, meta: Option<&PinMeta>) {
        let Some((kind, _)) = source.played_key() else {
            return;
        };
        let (title, subtitle, art_url) = meta
            .map(|m| (m.title.clone(), m.subtitle.clone(), m.art_url.clone()))
            .unwrap_or_default();
        self.send(AppCommand::PlayedMeta {
            source: source.clone(),
            title,
            subtitle: played_subtitle(kind, &subtitle),
            art_url,
        });
    }

    /// Çekirdek bu kaynaktan çalmayı kabul etti. Satırın yeri değişecekse (yeni ya da zaten en
    /// son çalınan değil) kenar çubuğu ve açık kitaplık yenilenir.
    pub fn on_source_played(&mut self, source: &QueueSource) {
        let Some((kind, key)) = source.played_key() else {
            return;
        };
        let Some(ui) = self.ui() else { return };
        let app = ui.global::<AppState>();
        let rows: Vec<(String, String, i32)> = app
            .get_library()
            .iter()
            .map(|r| (r.kind.to_string(), r.menu_id.to_string(), r.recent))
            .collect();
        let pinned = usize::try_from(app.get_library_pinned()).unwrap_or(0);
        if played_changes_sidebar(&rows, pinned, kind, &key) {
            self.reload_library_and_sidebar();
        }
    }

    fn toggle_pin(&mut self) {
        let Some((kind, key, meta)) = self.detail_pin.clone() else {
            return;
        };
        let Some(ui) = self.ui() else { return };
        let want = !ui.global::<DetailState>().get_pinned();
        let seq = self.page_gen;
        self.store(move |st| {
            match st.set_pinned(kind, &key, want) {
                Ok(()) => {
                    if want
                        && matches!(kind, PinKind::Album | PinKind::Artist | PinKind::Automatic)
                        && let Ok(j) = serde_json::to_string(&meta)
                    {
                        // ~100 yıl: önbellek temizlenene kadar kalır.
                        let _ = st.cache_put_scoped(
                            PIN_META_SCOPE,
                            &pin_meta_key(kind, &key),
                            &j,
                            3_153_600_000,
                        );
                    }
                    post_pages(move |p| {
                        if seq == p.page_gen
                            && let Some(ui) = p.ui()
                        {
                            ui.global::<DetailState>().set_pinned(want);
                        }
                        p.reload_library_and_sidebar();
                    });
                    toast(if want {
                        t("Sabitlendi")
                    } else {
                        t("Sabitleme kaldırıldı")
                    });
                }
                Err(e) => {
                    warn(format!("sabitlenemedi: {e:#}"));
                    toast(pin_error_text(st, want));
                }
            }
        });
    }

    /// Bağlı bilgisayarların hizmeti (testler kendi hizmetini verir; süreçtekine dokunmaz).
    fn lan_service(&self) -> Option<std::sync::Arc<crate::lan_service::LanService>> {
        #[cfg(test)]
        if self.test_lan.is_some() {
            return self.test_lan.clone();
        }
        super::devices::service()
    }

    /// Açık sayfa ortak hesap bilgisayarının bir listesiyse (bilgisayar kimliği, liste kimliği).
    fn account_playlist_route(&self) -> Option<(String, String)> {
        if self.route.0 != Page::Playlist {
            return None;
        }
        let Some(PlaylistRoute::Lan {
            host,
            view: super::LanView::Playlist(id),
        }) = PlaylistRoute::parse(&self.route.1)
        else {
            return None;
        };
        let service = self.lan_service()?;
        (crate::account_edit::playlist_editable(service.receiver().store(), &host)
            && crate::account_edit::list_writable(&id))
        .then_some((host, id))
    }

    fn local_playlist_id(&self) -> Option<i64> {
        match (self.route.0, PlaylistRoute::parse(&self.route.1)) {
            (Page::Playlist, Some(PlaylistRoute::Local(n))) => Some(n),
            _ => None,
        }
    }

    fn show_local_playlist(&mut self) {
        let (Some(view), Some(ui)) = (&mut self.local_view, self.ui.upgrade()) else {
            return;
        };
        let d = ui.global::<DetailState>();
        d.set_sort_field(view.sort.field as i32);
        d.set_sort_descending(view.sort.descending);
        // Satırlar yalnız Eklenme sırasında sürüklenerek sıralanır (diğer sıralamalar türetilmiş).
        let reorderable = matches!(view.sort.field, SortField::Added)
            && (ui.global::<crate::Phone>().get_active() || !view.sort.descending);
        let sorted = sorted_entries(&view.entries, view.sort);
        view.rows = sorted
            .iter()
            .map(|entry| {
                // Kimliksiz satır (yalnız elle kurulan değerde) depoda eşleşmez: işlem reddedilir.
                entry.entry_ref().unwrap_or_else(|| EntryRef {
                    position: entry.position,
                    entry_uid: String::new(),
                })
            })
            .collect();
        let (now, offset) = (now_ms() / 1000, flowy_store::local_utc_offset_min());
        self.detail_added = sorted
            .iter()
            .map(|entry| {
                entry
                    .added_at
                    .map(|at| crate::cards::when::added(at, now, offset))
                    .unwrap_or_default()
            })
            .collect();
        let tracks = sorted.iter().map(|entry| entry.track.clone()).collect();
        let mut vm = local_vm(t("Çalma listen"), &view.name, tracks);
        // Kapak liste sırasından (görünüm sıralamasından değil): ilk farklı albüm kapakları.
        vm.art_url = super::mosaic_art_url(
            view.entries.iter().map(|entry| &entry.track),
            super::LARGE_ART_PX,
        );
        let id = self.route.1.clone();
        let recency = super::playlist::local_recency(&view.entries);
        let empty = view.entries.is_empty();
        let pid = self.local_playlist_id();
        self.show_detail(Page::Playlist, &id, vm);
        self.detail_recency = recency;
        if let Some(n) = pid {
            self.enrich_on_show(n, empty);
        }
        if let Some(ui) = self.ui() {
            ui.global::<DetailState>().set_reorderable(reorderable);
        }
        self.publish_playlist_selection();
    }

    fn publish_multi_selection(&self) {
        if let Some(ui) = self.ui() {
            let pg = ui.global::<crate::Pages>();
            pg.set_multi_list(self.multi_list.as_str().into());
            pg.set_multi_selected(vec_model(
                self.multi_selection
                    .mask(self.lists.get(self.multi_list.as_str()).map_or(0, Vec::len)),
            ));
        }
    }

    /// Listenin seçilebilir satırları, ekrandaki sırayla. Diskografinin düz listesi yükleme
    /// sırasındadır ve süzülen yayınları da taşır.
    fn multi_rows(&self, list: &str) -> Vec<usize> {
        if list == RELEASE_LIST {
            self.artist.shown_rows()
        } else {
            (0..self.lists.get(list).map_or(0, Vec::len)).collect()
        }
    }

    fn select_multi(&mut self, list: &str, index: Option<usize>, control: bool, shift: bool) {
        if self.multi_list != list {
            self.multi_selection.clear();
            self.multi_list = list.to_owned();
        }
        let rows = self.multi_rows(list);
        if let Some(index) = index {
            self.multi_selection.click_in(&rows, index, control, shift);
        } else {
            self.multi_selection.select_in(&rows);
        }
        self.publish_multi_selection();
    }

    fn publish_playlist_selection(&self) {
        if let Some(ui) = self.ui() {
            let d = ui.global::<DetailState>();
            let mask = self.playlist_selection.mask(self.playlist_row_count());
            if !d.get_selected().iter().eq(mask.iter().copied()) {
                d.set_selected(vec_model(mask));
            }
            d.set_selected_count(self.playlist_selection.rows().len() as i32);
        }
    }

    /// Açık listedeki satırların kimlikleri: satır kimliği varsa o, yoksa şarkı ve kaçıncı kez
    /// geçtiği.
    fn detail_row_ids(&self) -> Vec<String> {
        let tracks = self.lists.get("detail").map_or(&[][..], Vec::as_slice);
        let uids: Vec<Option<&str>> = match (&self.local_view, &self.account_rows) {
            (Some(v), _) if self.local_playlist_id().is_some() => {
                v.rows.iter().map(|r| Some(r.entry_uid.as_str())).collect()
            }
            (_, Some(a)) => a.rows.iter().map(|(_, u)| u.as_deref()).collect(),
            _ => Vec::new(),
        };
        let mut seen: HashMap<String, usize> = HashMap::new();
        tracks
            .iter()
            .enumerate()
            .map(|(i, t)| {
                if let Some(uid) = uids.get(i).copied().flatten().filter(|u| !u.is_empty()) {
                    return format!("u:{uid}");
                }
                let key = track_key(t);
                let n = seen.entry(key.clone()).or_default();
                *n += 1;
                format!("{n}:{key}")
            })
            .collect()
    }

    /// Seçili satırlar kimlikleriyle: liste tazelenince aynı şarkılar seçili kalır.
    fn selected_ids(&self) -> (HashSet<String>, Option<String>) {
        if self.playlist_selection.rows().is_empty() {
            return Default::default();
        }
        let ids = self.detail_row_ids();
        (
            self.playlist_selection
                .rows()
                .iter()
                .filter_map(|i| ids.get(*i).cloned())
                .collect(),
            self.playlist_selection
                .anchor()
                .and_then(|i| ids.get(i).cloned()),
        )
    }

    fn restore_selected(&mut self, (held, anchor): (HashSet<String>, Option<String>)) {
        if !held.is_empty() {
            let ids = self.detail_row_ids();
            let rows = (0..ids.len()).filter(|i| held.contains(&ids[*i]));
            let anchor = anchor.and_then(|a| ids.iter().position(|i| *i == a));
            self.playlist_selection.restore(rows.collect(), anchor);
        }
        self.publish_playlist_selection();
    }

    fn playlist_row_count(&self) -> usize {
        if matches!(self.route.0, Page::Album | Page::Playlist) {
            self.ui()
                .filter(|ui| ui.global::<DetailState>().get_status() == 1)
                .and_then(|_| self.lists.get("detail"))
                .map_or(0, Vec::len)
        } else {
            0
        }
    }

    fn clear_playlist_selection(&mut self) {
        self.multi_selection.clear();
        self.multi_list.clear();
        self.publish_multi_selection();
        self.playlist_selection.clear();
        self.publish_playlist_selection();
    }

    fn change_playlist_sort(&mut self, index: i32, descending: bool) {
        if self.lan_view.is_some() {
            if let Some(field) = SortField::from_index(index) {
                self.change_lan_sort(PlaylistSort { field, descending });
            }
            return;
        }
        if matches!(
            PlaylistRoute::parse(&self.route.1),
            Some(PlaylistRoute::LocalLibrary)
        ) && self.route.0 == Page::Playlist
        {
            self.change_local_library_sort(index, descending);
            return;
        }
        if let (Some(vm), Some(field)) =
            (self.unsorted_detail.clone(), SortField::from_index(index))
        {
            self.detail_sort = PlaylistSort { field, descending };
            self.clear_playlist_selection();
            if let Some(ui) = self.ui() {
                let d = ui.global::<DetailState>();
                d.set_sort_field(index);
                d.set_sort_descending(descending);
            }
            let (page, id) = self.route.clone();
            self.detail_shown = None;
            self.show_detail(page, &id, vm);
            return;
        }
        let (Some(id), Some(field)) = (self.local_playlist_id(), SortField::from_index(index))
        else {
            return;
        };
        let Some(view) = &mut self.local_view else {
            return;
        };
        let sort = PlaylistSort { field, descending };
        view.sort = sort;
        self.playlist_selection.clear();
        self.detail_shown = None;
        self.show_local_playlist();
        self.store(move |st| {
            if let Err(err) = st.set(&sort_setting(id), &sort) {
                warn(format!("liste sıralaması kaydedilemedi: {err:#}"));
                toast(t("Liste sıralaması kaydedilemedi"));
            }
        });
    }

    fn delete_playlist_selection(&mut self) {
        if let (Some(id), Some(view)) = (self.local_playlist_id(), &self.local_view) {
            let rows = self
                .playlist_selection
                .rows()
                .iter()
                .filter_map(|&i| view.rows.get(i).cloned())
                .collect();
            self.remove_playlist_rows(id, rows);
        }
    }

    fn find_playlist_duplicates(&mut self) {
        if let Some(id) = self.local_playlist_id() {
            self.open_duplicates_dialog(id);
        }
    }

    /// Görülen satırları kaldırır. Önceki/sonraki liste ve silme depoda tek yazma işleminde:
    /// geçmiş adımına başka cihazın değişikliği girmez; satırlar taşınmışsa hiçbiri silinmez.
    fn remove_playlist_rows(&self, id: i64, rows: Vec<EntryRef>) {
        if rows.is_empty() {
            return;
        }
        self.store(move |st| rows_removed(id, st.remove_playlist_rows(id, &rows)));
    }

    fn restore_playlist_rows(&self, id: i64, entries: Vec<PlaylistEntry>) {
        self.store(move |st| match st.restore_playlist_entries(id, &entries) {
            Ok(()) => post_pages(move |p| {
                p.refresh_playlist_after_edit(id);
                toast(t("Şarkılar listeye geri eklendi"));
            }),
            Err(err) => {
                warn(format!("listeye geri eklenemedi: {err:#}"));
                toast(t("Şarkılar listeye geri eklenemedi"));
            }
        });
    }

    /// Bir telefon bu yerel listelerin satırlarını değiştirdi (ekleme, çıkarma ya da yalnız
    /// taşıma): açık liste yeniden okunur. Eski satır konumlarıyla düzenleme yapılmaz; seçim
    /// de yeniden yüklemede temizlenir.
    pub fn local_playlists_edited(&mut self, ids: &[i64]) {
        if let Some(id) = self.local_playlist_id()
            && ids.contains(&id)
        {
            self.refresh_playlist_after_edit(id);
        }
    }

    pub(super) fn refresh_playlist_after_edit(&mut self, id: i64) {
        if self.local_playlist_id() == Some(id) {
            self.reload_detail();
        }
        self.reload_library_and_sidebar();
    }

    fn reload_detail(&mut self) {
        if matches!(self.route.0, Page::Album | Page::Artist | Page::Playlist) {
            let (page, id) = self.route.clone();
            // Önceki yüklemenin geç gelen yanıtı bunu ezmesin.
            self.route_gen += 1;
            self.load_detail(page, &id);
        }
    }

    // --- Bağlam menüsü ---

    fn open_menu(&mut self, ctx: MenuCtx, title: String, entries: Vec<MenuEntry>, x: f32, y: f32) {
        self.open_menu_with_subs(ctx, title, entries, Vec::new(), x, y);
    }

    /// `subs[i]`: ana giriş `i`nin alt menüsü (alt menüsü olmayanda boş).
    fn open_menu_with_subs(
        &mut self,
        ctx: MenuCtx,
        title: String,
        entries: Vec<MenuEntry>,
        subs: Vec<Vec<MenuEntry>>,
        x: f32,
        y: f32,
    ) {
        let Some(ui) = self.ui() else { return };
        self.menu_gen += 1;
        let (entries, subs) = if matches!(ctx, MenuCtx::Track { .. })
            && ui.global::<crate::Theme>().get_kind() == 9
        {
            crate::flowtube::menu_duzeni(entries, subs)
        } else {
            (entries, subs)
        };
        let m = ui.global::<MenuState>();
        m.set_title(super::ui_text(&title));
        m.set_subtitle(super::ui_text(&menu_subtitle(&ctx)));
        m.set_art(m.get_next_art());
        m.set_next_art(Image::default());
        m.set_icons(entries.iter().any(|e| !e.icon.is_empty()));
        m.set_entries(vec_model(entries));
        m.invoke_close_sub();
        m.set_x(x);
        m.set_y(y);
        m.set_open(true);
        self.menu = Some(ctx);
        self.menu_subs = subs;
    }

    fn close_menu(&mut self) {
        self.menu = None;
        self.menu_gen += 1;
        self.menu_subs.clear();
        if let Some(ui) = self.ui() {
            let m = ui.global::<MenuState>();
            m.set_open(false);
            m.invoke_close_sub();
        }
    }

    fn row_menu(&mut self, list: SharedString, index: i32, key: &str, x: f32, y: f32) {
        self.note_search_touch(list.as_str());
        let index = self.keyed_row(&list, index, key);
        let Ok(i) = usize::try_from(index) else {
            return;
        };
        let Some(track) = self
            .lists
            .get(list.as_str())
            .and_then(|v| v.get(i))
            .cloned()
        else {
            return;
        };
        if list.as_str() == "detail"
            && self.playlist_selection.rows().contains(&i)
            && self.playlist_selection.rows().len() > 1
        {
            let tracks = self
                .playlist_selection
                .rows()
                .iter()
                .filter_map(|&i| self.lists.get("detail")?.get(i).cloned())
                .collect();
            let rows = self
                .local_view
                .as_ref()
                .map(|v| {
                    self.playlist_selection
                        .rows()
                        .iter()
                        .filter_map(|&i| v.rows.get(i).cloned())
                        .collect()
                })
                .unwrap_or_default();
            self.bulk_menu(tracks, rows, self.local_playlist_id(), None, x, y);
            return;
        }
        if self.multi_list == list.as_str()
            && self.multi_selection.rows().contains(&i)
            && self.multi_selection.rows().len() > 1
        {
            let tracks = self
                .multi_rows(list.as_str())
                .into_iter()
                .filter(|i| self.multi_selection.rows().contains(i))
                .filter_map(|i| self.lists.get(list.as_str())?.get(i).cloned())
                .collect();
            self.bulk_menu(tracks, Vec::new(), None, None, x, y);
            return;
        }
        let liked = self.is_hearted(&track_key(&track));
        let in_local = list.as_str() == "detail"
            && (self.local_playlist_id().is_some() || self.account_playlist_route().is_some());
        let dl = self.menu_dl_code(&track);
        let facts =
            personal::PersonalFacts::new(self.personal.get(&track_key(&track)), &self.tag_counts);
        let (mut entries, mut subs) = menu_entries_with(&track, liked, in_local, dl, Some(&facts));
        // The move entries make sense only in the list's own order (a sorted view would put the
        // song next to the wrong neighbour on the computer).
        if list.as_str() == "detail"
            && self.detail_sort.is_own_order()
            && let Some((host, _)) = self.account_playlist_route()
            && self.lan_service().is_some_and(|s| {
                crate::account_edit::playlists_supported(s.receiver().store(), &host)
            })
        {
            // Şarkı sırası bilgisayardaki listede de değişir (Başa / Bir yukarı / Bir aşağı).
            let at = entries
                .iter()
                .position(|e| e.danger)
                .unwrap_or(entries.len());
            let mv = |label: &str, action: i32, icon: &str| MenuEntry {
                label: label.into(),
                action,
                enabled: true,
                icon: icon.into(),
                group: 2,
                danger: false,
                ..Default::default()
            };
            let moves = vec![
                mv(t("Başa taşı"), ACCT_MOVE_TOP, "chevrons-up"),
                mv(t("Bir yukarı taşı"), ACCT_MOVE_UP, "chevron-up"),
                mv(t("Bir aşağı taşı"), ACCT_MOVE_DOWN, "chevron-down"),
            ];
            let n = moves.len();
            entries.splice(at..at, moves);
            subs.splice(at..at, vec![Vec::new(); n]);
        }
        let tags: Vec<String> = facts
            .all_tags
            .iter()
            .take(personal::TAG_MENU_MAX)
            .map(|t| t.label.clone())
            .collect();
        let title = track.title.clone();
        let acct = (list == "detail")
            .then(|| self.account_row_at(i, &track))
            .flatten();
        let row = (list == "detail")
            .then(|| {
                let pid = self.local_playlist_id()?;
                let row = self.local_view.as_ref()?.rows.get(i)?.clone();
                Some((pid, row))
            })
            .flatten();
        self.open_menu_with_subs(
            MenuCtx::Track {
                track,
                list: list.to_string(),
                index: i,
                tags,
                row,
                acct,
            },
            title,
            entries,
            subs,
            x,
            y,
        );
    }

    fn bulk_menu(
        &mut self,
        tracks: Vec<Track>,
        rows: Vec<EntryRef>,
        playlist: Option<i64>,
        queue: Option<usize>,
        x: f32,
        y: f32,
    ) {
        let editable = playlist.is_some() || queue.is_some();
        let can_move = queue.is_some()
            || self
                .local_view
                .as_ref()
                .is_some_and(|v| matches!(v.sort.field, SortField::Added));
        let entries = [
            (t("Sıraya ekle"), "list-plus", 0),
            (t("Listeye ekle"), "plus", 1),
            (t("Kaldır"), "trash-2", 2),
            (t("Üste taşı"), "chevron-up", 3),
            (t("Alta taşı"), "chevron-down", 4),
        ]
        .into_iter()
        .filter(|(_, _, action)| *action < 2 || (editable && (*action == 2 || can_move)))
        .map(|(label, icon, action)| MenuEntry {
            label: label.into(),
            icon: icon.into(),
            action,
            enabled: true,
            ..Default::default()
        })
        .collect();
        self.open_menu(
            MenuCtx::Bulk {
                tracks,
                rows,
                playlist,
                queue,
            },
            t("Şarkı seçenekleri").into(),
            entries,
            x,
            y,
        );
    }

    fn move_playlist_bulk(&self, id: i64, rows: Vec<EntryRef>, top: bool) {
        let top = top ^ self.local_view.as_ref().is_some_and(|v| v.sort.descending);
        self.store(move |st| match st.move_playlist_rows(id, &rows, top) {
            Ok(change) => post_pages(move |p| {
                p.record_list_edit(id, change.before, change.after);
                p.refresh_playlist_after_edit(id);
            }),
            Err(e) => {
                warn(format!("liste sırası: {e:#}"));
                list_edit_toast(&e, t("Liste sıralanamadı"));
                post_pages(move |p| p.refresh_playlist_after_edit(id));
            }
        });
    }

    fn playlist_export_menu(&mut self, x: f32, y: f32) {
        if self.route.0 != Page::Playlist {
            return;
        }
        let Some(ui) = self.ui() else { return };
        let detail = ui.global::<DetailState>();
        if detail.get_status() != 1 {
            return;
        }
        let Some(tracks) = self.lists.get("detail").cloned() else {
            return;
        };
        let title = detail.get_title().to_string();
        let entries = ["M3U8 olarak dışa aktar", "JSON olarak dışa aktar"]
            .into_iter()
            .enumerate()
            .map(|(i, label)| MenuEntry {
                label: label.into(),
                action: i as i32,
                icon: "download".into(),
                group: 0,
                enabled: true,
                danger: false,
                ..Default::default()
            })
            .collect();
        self.open_menu(
            MenuCtx::PlaylistExport { title, tracks },
            "Çalma listesi".into(),
            entries,
            x,
            y,
        );
    }

    fn export_playlist(title: String, tracks: Vec<Track>, format: crate::transfer::PlaylistFormat) {
        crate::transfer::select_file(
            true,
            format.extension(),
            "Flowy - Çalma listesi",
            move |path| {
                let result = path.and_then(|path| {
                    path.map(|p| crate::transfer::export_playlist(&p, &title, &tracks, format))
                        .transpose()
                });
                match result {
                    Ok(Some(0)) => toast("Çalma listesi dışa aktarıldı"),
                    Ok(Some(skipped)) => toast_owned(format!(
                        "Çalma listesi dışa aktarıldı; bağlantısı olmayan {skipped} şarkı atlandı"
                    )),
                    Ok(None) => {}
                    Err(e) => {
                        warn(format!("liste dışa aktarımı: {e:#}"));
                        toast("Çalma listesi dışa aktarılamadı");
                    }
                }
            },
        );
    }

    fn menu_activate(&mut self, action: i32) {
        let Some(ctx) = self.menu.clone() else { return };
        let (x, y) = self
            .ui()
            .map(|ui| {
                let m = ui.global::<MenuState>();
                (m.get_x(), m.get_y())
            })
            .unwrap_or_default();
        self.close_menu();
        match ctx {
            MenuCtx::Bulk {
                tracks,
                rows,
                playlist,
                queue,
            } => match action {
                0 => self.send(AppCommand::AddLastMany(tracks)),
                1 => self.pick_playlist(tracks, x, y),
                2 => {
                    if let Some(id) = playlist {
                        self.remove_playlist_rows(id, rows);
                    } else if let Some(i) = queue {
                        with_shell(|sh| sh.delete_queue_selection(i));
                    }
                }
                3 | 4 => {
                    if let Some(id) = playlist {
                        self.move_playlist_bulk(id, rows, action == 3);
                    } else if let Some(i) = queue {
                        with_shell(|sh| sh.move_queue_edge(i, action == 3));
                    }
                }
                _ => {}
            },
            MenuCtx::AccountList { playlist } => match action {
                ACCT_LIST_RENAME => {
                    let title = self
                        .ui()
                        .map(|ui| ui.global::<DetailState>().get_title().to_string())
                        .unwrap_or_default();
                    self.open_dialog(
                        DialogCtx::RenameAccountPlaylist(playlist),
                        t("Listeyi yeniden adlandır"),
                        "",
                        true,
                        &title,
                        t("Kaydet"),
                        false,
                    );
                }
                ACCT_LIST_DELETE => self.account_delete_list(playlist),
                _ => {}
            },
            MenuCtx::Track {
                track,
                list,
                index,
                tags,
                row,
                acct,
            } => {
                if matches!(action, ACCT_MOVE_TOP | ACCT_MOVE_UP | ACCT_MOVE_DOWN) {
                    self.account_move_row(index, action, acct, &track);
                    return;
                }
                if action == menu_ctl::CARD_HIDE_ARTIST && list == "home-card" {
                    self.hide_card_artist(&CardItem {
                        kind: "track".into(),
                        id: track_key(&track).into(),
                        title: track.title.clone().into(),
                        ..Default::default()
                    });
                    return;
                }
                if self.personal_menu_action(&track, &tags, action) {
                    return;
                }
                if let Some((id, _)) = usize::try_from(action - super::GO_ARTIST_BASE)
                    .ok()
                    .and_then(|i| super::track_artists(&track).into_iter().nth(i))
                {
                    self.navigate(Page::Artist, &id);
                    return;
                }
                let Some(a) = MenuAction::from_index(action) else {
                    return;
                };
                if a == MenuAction::Snooze {
                    self.snooze_automatic(track, false);
                    return;
                }
                if a == MenuAction::RejectRecommendation && self.automatic.private {
                    self.snooze_automatic(track.clone(), false);
                }
                match menu_effect(a, &track) {
                    Some(MenuEffect::Command(cmd)) => {
                        if self.pc_only_like_blocked(&cmd) {
                            return;
                        }
                        // Android: ayna girdisi YouTube Music dışındaysa ya da kimliği geçersizse
                        // tek şarkı indirmesi de başlatılmaz.
                        if let AppCommand::DownloadTrack(tr) = &cmd
                            && dl_ctl::track_download_blocked(tr)
                        {
                            toast(t("Bu şarkı indirilemez"));
                            return;
                        }
                        let msg = match &cmd {
                            AppCommand::AddLast(_) => Some(t("Sıraya eklendi")),
                            AppCommand::AddNext(_) => Some(t("Sıradaki şarkı olarak eklendi")),
                            AppCommand::StartRadio(_) => Some(t("Radyo hazırlanıyor")),
                            AppCommand::DownloadTrack(_) => Some(t("İndirme başladı")),
                            AppCommand::RemoveDownload(_) => Some(t("İndirilenlerden kaldırıldı")),
                            _ => None,
                        };
                        if self.try_send(cmd)
                            && let Some(m) = msg
                        {
                            toast(m);
                        }
                    }
                    Some(MenuEffect::Navigate(page, id)) => self.navigate(page, &id),
                    Some(MenuEffect::LanOffline(tr, on)) => {
                        let ok = if on {
                            super::devices::download_offline(&tr)
                        } else {
                            super::devices::remove_offline(&tr)
                        };
                        if ok {
                            toast(if on {
                                t("Çevrimdışı indirme başladı")
                            } else {
                                t("Çevrimdışı kopya kaldırıldı")
                            });
                        }
                    }
                    Some(MenuEffect::PickPlaylist) => self.pick_playlist(vec![track], x, y),
                    Some(MenuEffect::BlockTrack) => self.set_track_block(track, true),
                    Some(MenuEffect::EditNote) => self.note_dialog(track),
                    Some(MenuEffect::Details) => self.open_track_details(track),
                    Some(MenuEffect::OtherRecording) => self.open_other_recordings(track, x, y),
                    Some(MenuEffect::ShareFile) => {
                        let title = track.title.clone();
                        self.share_file_export(
                            flowy_import::share_file::ShareKind::Track,
                            title,
                            vec![track],
                        );
                    }
                    Some(MenuEffect::ShareCard) => self.share_song(track),
                    Some(MenuEffect::OpenSongTrim) => {
                        if let Some(ui) = self.ui() {
                            let st = ui.global::<AudioState>();
                            st.set_show_trim(true);
                            st.set_tune_open(true);
                        }
                    }
                    Some(MenuEffect::RemoveFromPlaylist) => {
                        if list == "detail"
                            && let Some(acct) = acct
                        {
                            // Satır oluşturulurken taşınan kimlik hedeflenir; görünüm ya da
                            // ayna değiştiyse hiçbir satır çıkarılmaz ve liste yenilenir.
                            self.account_remove_row(&acct, &track);
                        } else if list == "detail" && self.account_playlist_route().is_some() {
                            // Satırın kimliği yok ya da görünüm değişti: sessizce hiçbir şey
                            // yapma, kullanıcıya söyle ve listeyi yenile.
                            toast_owned(crate::account_edit::row_changed());
                            self.lan_changed();
                        } else if list == "detail"
                            && let Some((pid, row)) = row
                        {
                            // Menü açılırken yakalanan satır: liste arada yenilendiyse depo
                            // konum + kimliği doğrular, uyuşmazsa hiçbir satır silinmez ve
                            // kullanıcı uyarılır. Başka listeye geçildiyse hiç gönderilmez.
                            if self.local_playlist_id() == Some(pid) {
                                self.remove_playlist_rows(pid, vec![row]);
                            } else {
                                toast(list_changed_text());
                                self.reload_detail();
                            }
                        } else if list == "detail" && self.account_playlist_route().is_some() {
                            // Bilgisayar listesinde satırın kimliği yok ya da bozuk: çıkarılacak
                            // satır adlandırılamaz. Sessiz kalmak yerine uyarılır, liste yenilenir.
                            toast_owned(crate::account_edit::row_changed());
                            self.lan_changed();
                        }
                    }
                    None => {}
                }
            }
            MenuCtx::PickPlaylist {
                tracks,
                lists,
                account,
            } => {
                if action >= PICK_ACCOUNT_BASE {
                    if let Some((host, pid, name)) = usize::try_from(action - PICK_ACCOUNT_BASE)
                        .ok()
                        .and_then(|i| account.get(i).cloned())
                        && let Some(service) = super::devices::service()
                    {
                        match crate::account_edit::add_to_playlist(
                            service.receiver().store(),
                            &host,
                            &pid,
                            &tracks,
                        ) {
                            Ok(_) => {
                                toast_owned(tf("“{name}” listesine eklendi", &[("name", &name)]));
                                self.lan_changed();
                            }
                            Err(msg) => toast_owned(msg),
                        }
                    }
                } else if action == PICK_NEW_ACCOUNT {
                    self.open_dialog(
                        DialogCtx::NewAccountPlaylist { add: tracks },
                        t("Yeni bilgisayar listesi"),
                        "",
                        true,
                        "",
                        t("Oluştur"),
                        false,
                    );
                } else if action == PICK_NEW {
                    self.new_playlist_dialog(tracks);
                } else if let Some((id, name)) = usize::try_from(action - PICK_BASE)
                    .ok()
                    .filter(|i| *i < PICK_LOCAL_MAX)
                    .and_then(|i| lists.get(i).cloned())
                {
                    self.store(move |st| match st.add_to_playlist(id, &tracks) {
                        Ok(()) => {
                            toast_owned(tf("“{name}” listesine eklendi", &[("name", &name)]));
                            post_pages(|p| p.reload_library_and_sidebar());
                        }
                        Err(e) => {
                            warn(format!("listeye eklenemedi: {e:#}"));
                            toast(t("Listeye eklenemedi"));
                        }
                    });
                }
            }
            MenuCtx::OtherRecording { track, candidates } => {
                self.other_recording_picked(track, &candidates, action);
            }
            MenuCtx::Card(card, subs) => self.card_action(card, *subs, action, x, y),
            MenuCtx::PlaylistExport { title, tracks } => match action {
                0 => Self::export_playlist(title, tracks, crate::transfer::PlaylistFormat::M3u8),
                1 => Self::export_playlist(title, tracks, crate::transfer::PlaylistFormat::Json),
                _ => {}
            },
            MenuCtx::Download { target, tracks } => self.dl_menu_action(target, tracks, action),
        }
    }

    fn pick_playlist(&mut self, tracks: Vec<Track>, x: f32, y: f32) {
        if self
            .ui()
            .is_some_and(|ui| !ui.global::<crate::Phone>().get_active())
        {
            self.desktop_picker(tracks, x, y, false);
            return;
        }
        self.store(move |st| {
            let lists: Vec<(i64, String)> = st
                .playlists_sorted(flowy_store::LibrarySort::Recent)
                .unwrap_or_default()
                .into_iter()
                .map(|p| (p.id, p.name))
                .collect();
            let pick = super::devices::service()
                .map(|s| crate::account_edit::account_pick(s.receiver().store(), &tracks))
                .unwrap_or_default();
            let account: Vec<(String, String, String)> = pick
                .rows
                .iter()
                .filter(|r| r.enabled)
                .map(|r| (r.host_id.clone(), r.id.clone(), r.name.clone()))
                .collect();
            let enabled_labels: Vec<String> = pick
                .rows
                .iter()
                .filter(|r| r.enabled)
                .map(|r| crate::account_edit::row_label_in(r, &pick.rows))
                .collect();
            // Bilgisayarın listeleri kapalıysa gri gösterilir; nedeni bildirimle söylenir.
            let greyed: Vec<(String, bool)> = pick
                .rows
                .iter()
                .filter(|r| !r.enabled)
                .map(|r| {
                    let placeholder = r.id.is_empty();
                    (
                        if placeholder {
                            r.name.clone()
                        } else {
                            crate::account_edit::row_label_in(r, &pick.rows)
                        },
                        placeholder,
                    )
                })
                .collect();
            let hint = pick.hint.clone();
            let can_create = super::devices::service().is_some_and(|s| {
                let st = s.receiver().store();
                crate::account_edit::home_host(st)
                    .is_some_and(|h| crate::account_edit::playlists_supported(st, &h))
            });
            post_pages(move |p| {
                let mut entries = vec![MenuEntry {
                    label: t("Yeni çalma listesi…").into(),
                    action: PICK_NEW,
                    enabled: true,
                    icon: "plus".into(),
                    group: 0,
                    danger: false,
                    ..Default::default()
                }];
                if can_create {
                    entries.push(MenuEntry {
                        label: t("Yeni bilgisayar listesi…").into(),
                        action: PICK_NEW_ACCOUNT,
                        enabled: true,
                        icon: "plus".into(),
                        group: 0,
                        danger: false,
                        ..Default::default()
                    });
                }
                entries.extend(
                    lists
                        .iter()
                        .enumerate()
                        .take(PICK_LOCAL_MAX)
                        .map(|(i, (_, n))| MenuEntry {
                            label: n.as_str().into(),
                            action: pick_local_action(i).unwrap_or(PICK_BASE),
                            enabled: true,
                            icon: "list-music".into(),
                            group: 1,
                            danger: false,
                            ..Default::default()
                        }),
                );
                entries.extend(
                    enabled_labels
                        .iter()
                        .enumerate()
                        .map(|(i, label)| MenuEntry {
                            label: label.as_str().into(),
                            action: pick_account_action(i).unwrap_or(PICK_ACCOUNT_BASE),
                            enabled: true,
                            icon: "list-music".into(),
                            group: 2,
                            danger: false,
                            ..Default::default()
                        }),
                );
                entries.extend(greyed.iter().map(|(label, _)| MenuEntry {
                    label: label.as_str().into(),
                    action: 0,
                    enabled: false,
                    icon: "list-music".into(),
                    group: 2,
                    danger: false,
                    ..Default::default()
                }));
                // Neden gri / eklemeler neden bekler: seçilebilir satır varken de söylenir.
                if !hint.is_empty() {
                    toast_owned(hint);
                }
                p.open_menu(
                    MenuCtx::PickPlaylist {
                        tracks,
                        lists,
                        account,
                    },
                    t("Listeye ekle").into(),
                    entries,
                    x,
                    y,
                );
            });
        });
    }

    // --- Şarkı ayrıntıları ve başka kayıt seçimi ---

    /// Çalan şarkının "..." menüsü (oynatıcı çubuğu): şarkı satırı menüsüyle aynı girişler.
    /// Çalan şarkı menüsündeki "Bunu önerme" ile aynı iş, düğmeden.
    fn now_reject(&mut self) {
        let Some(track) = self.now_track.clone() else {
            return;
        };
        if self.automatic.private {
            self.snooze_automatic(track.clone(), false);
        }
        self.try_send(AppCommand::RejectRecommendation(track));
    }

    pub(crate) fn now_menu(&mut self, x: f32, y: f32) {
        let Some(track) = self.now_track.clone() else {
            return;
        };
        let liked = self.is_hearted(&track_key(&track));
        let dl = self.menu_dl_code(&track);
        let facts =
            personal::PersonalFacts::new(self.personal.get(&track_key(&track)), &self.tag_counts);
        let (mut entries, mut subs) = menu_entries_with(&track, liked, false, dl, Some(&facts));
        // Kırpma çalan şarkıya ayarlanır: giriş yalnız bu menüde (liste grubunun sonunda).
        let at = entries
            .iter()
            .position(|e| e.group > 1)
            .unwrap_or(entries.len());
        entries.insert(
            at,
            MenuEntry {
                label: t("Kırpma ayarları").into(),
                action: MenuAction::SongTrim.index(),
                enabled: true,
                icon: "scissors".into(),
                group: 1,
                ..Default::default()
            },
        );
        subs.insert(at, Vec::new());
        let tags: Vec<String> = facts
            .all_tags
            .iter()
            .take(personal::TAG_MENU_MAX)
            .map(|t| t.label.clone())
            .collect();
        let title = track.title.clone();
        self.open_menu_with_subs(
            MenuCtx::Track {
                track,
                list: "now".to_string(),
                index: 0,
                tags,
                row: None,
                acct: None,
            },
            title,
            entries,
            subs,
            x,
            y,
        );
    }

    /// Çekirdekten yerel verileri ister (ağ yok), iletişim kutusunda gösterir.
    fn open_track_details(&mut self, track: Track) {
        let Some(h) = self.handle.clone() else {
            toast(t("Oynatıcı henüz hazır değil"));
            return;
        };
        let (tx, rx) = crossbeam_channel::bounded(1);
        h.send(AppCommand::TrackDetails {
            track: track.clone(),
            reply: tx,
        });
        std::thread::spawn(
            move || match rx.recv_timeout(std::time::Duration::from_secs(5)) {
                Ok(d) => post_pages(move |p| p.show_track_details(track, d)),
                Err(_) => toast(t("Ayrıntılar alınamadı")),
            },
        );
    }

    fn show_track_details(&mut self, track: Track, details: flowy_core::stream_info::TrackDetails) {
        let normalize = self
            .ui()
            .is_some_and(|ui| ui.global::<SettingsState>().get_normalize());
        let rows = super::track_details::rows(&track, &details, normalize, track.duration_ms);
        let body = super::track_details::text(&rows);
        self.open_dialog(
            DialogCtx::TrackDetails {
                // The video that actually plays: the chosen recording's, when there is one.
                id: details
                    .alternative
                    .as_ref()
                    .map_or_else(|| track.id.clone(), |a| a.id.clone()),
            },
            t("Şarkı ayrıntıları"),
            "",
            false,
            "",
            t("Kimliği kopyala"),
            false,
        );
        if let Some(ui) = self.ui() {
            let d = ui.global::<DialogState>();
            d.set_body(super::safe_text(&body, 2000).into());
            d.set_cancel_label(t("Kapat").into());
        }
    }

    /// Aynı ad + ana sanatçıyla YouTube Music'te arar, en çok 10 aday gösterir.
    fn open_other_recordings(&mut self, track: Track, x: f32, y: f32) {
        let Some(meta) = self.meta() else {
            toast(t("Arama henüz hazır değil"));
            return;
        };
        toast(t("Başka kayıtlar aranıyor…"));
        let query = flowy_core::search_query(&track);
        meta.clone().spawn(async move {
            let yt = meta.yt.clone();
            let res = guarded(async move { yt.search(&query).await }).await;
            post_pages(move |p| p.other_recordings_found(track, res, x, y));
        });
    }

    fn other_recordings_found(
        &mut self,
        track: Track,
        res: flowy_plugin_api::ProviderResult<flowy_plugin_api::SearchResults>,
        x: f32,
        y: f32,
    ) {
        let results = match res {
            Ok(r) => r.tracks,
            Err(e) => {
                warn(format!("başka kayıt araması: {}", e.message));
                toast(t("Başka kayıtlar alınamadı"));
                return;
            }
        };
        let candidates = flowy_core::rank_candidates(&track, &results);
        if candidates.len() < 2 {
            toast(t("Başka kayıt bulunamadı"));
            return;
        }
        self.store(move |st| {
            let chosen = st.alternative(&track.provider, &track.id);
            post_pages(move |p| p.open_alternative_menu(track, candidates, chosen, x, y));
        });
    }

    fn open_alternative_menu(
        &mut self,
        track: Track,
        candidates: Vec<flowy_core::Candidate>,
        chosen: Option<flowy_store::Alternative>,
        x: f32,
        y: f32,
    ) {
        let mut entries = Vec::new();
        if chosen.is_some() {
            entries.push(MenuEntry {
                label: t("Varsayılana dön").into(),
                action: ALT_RESET,
                enabled: true,
                icon: "x".into(),
                group: 0,
                ..Default::default()
            });
        }
        for (i, c) in candidates.iter().enumerate() {
            let selected = match &chosen {
                Some(a) => a.provider == c.track.provider && a.id == c.track.id,
                None => c.is_default,
            };
            entries.push(MenuEntry {
                label: super::ui_text(&super::track_details::candidate_label(c)),
                action: ALT_BASE + i as i32,
                enabled: true,
                icon: if selected { "check" } else { "disc-3" }.into(),
                group: 1,
                active: selected,
                ..Default::default()
            });
        }
        let title = t("Başka kayıt seç").to_string();
        self.open_menu(
            MenuCtx::OtherRecording { track, candidates },
            title,
            entries,
            x,
            y,
        );
    }

    fn other_recording_picked(
        &mut self,
        track: Track,
        candidates: &[flowy_core::Candidate],
        action: i32,
    ) {
        let pick = if action == ALT_RESET {
            None
        } else {
            let Some(c) = usize::try_from(action - ALT_BASE)
                .ok()
                .and_then(|i| candidates.get(i))
            else {
                return;
            };
            // Varsayılan kaydı seçmek seçimi temizlemekle aynıdır.
            (!c.is_default).then(|| flowy_store::Alternative {
                provider: c.track.provider.clone(),
                id: c.track.id.clone(),
                title: c.track.title.clone(),
                kind: c.kind.as_str().to_string(),
                duration_ms: c.track.duration_ms,
            })
        };
        let reset = pick.is_none();
        self.store(move |st| {
            let res = match &pick {
                Some(alt) => st.set_alternative(&track.provider, &track.id, alt),
                None => st.clear_alternative(&track.provider, &track.id).map(|_| ()),
            };
            match res {
                Ok(()) => post_pages(move |p| {
                    p.send(AppCommand::AlternativeChanged(track));
                    toast(if reset {
                        t("Varsayılan kayda dönüldü")
                    } else {
                        t("Bu kayıt artık bu şarkı için çalacak")
                    });
                }),
                Err(e) => {
                    warn(format!("başka kayıt kaydedilemedi: {e:#}"));
                    toast(t("Seçim kaydedilemedi"));
                }
            }
        });
    }

    // --- İletişim kutusu ---

    #[allow(clippy::too_many_arguments)]
    fn open_dialog(
        &mut self,
        ctx: DialogCtx,
        title: &str,
        body: &str,
        input: bool,
        text: &str,
        confirm: &str,
        destructive: bool,
    ) {
        let Some(ui) = self.ui() else { return };
        let d = ui.global::<DialogState>();
        d.set_title(super::ui_text(title));
        d.set_body(super::safe_text(body, 600).into());
        d.set_input(input);
        d.set_text(super::safe_text(text, 600).into());
        d.set_placeholder(t("Ad").into());
        d.set_suggestions(vec_model(Vec::new()));
        d.set_confirm_label(confirm.into());
        d.set_cancel_label(t("Vazgeç").into());
        d.set_destructive(destructive);
        crate::diag::note_action("iletişim kutusu açıldı");
        d.set_check_label(SharedString::new());
        d.set_checked(false);
        d.set_link_label(SharedString::new());
        d.set_rows(vec_model(Vec::new()));
        d.set_rows_single(false);
        d.set_open(true);
        self.dialog = Some(ctx);
    }

    /// Vazgeç / Esc / arka plan: sayaç onayında bu "Hayır" demektir.
    fn dialog_cancel(&mut self) {
        if matches!(self.dialog, Some(DialogCtx::CounterConsent)) {
            self.answer_counter_consent(false);
        }
        if let Some(DialogCtx::CrashReport(paths)) = &self.dialog {
            crate::reports::skip(paths);
        }
        self.dialog_close();
    }

    fn answer_counter_consent(&mut self, yes: bool) {
        if let Some(ui) = self.ui() {
            ui.global::<SettingsState>().set_counter(yes);
        }
        self.update_counter_access(yes);
        self.persist(flowy_store::COUNTER_ENABLED_KEY, yes);
        self.persist(flowy_store::COUNTER_ASKED_KEY, true);
    }

    fn update_counter_access(&mut self, enabled: bool) {
        let allowed = enabled && !self.counter_private;
        counter::set_allowed(allowed);
        if !allowed {
            self.publish_now_stats(
                self.now_track.as_ref().and_then(|t| t.view_count),
                None,
                false,
            );
            if self.route.0 == Page::Artist {
                self.artist_stats.flowy_month = Some(None);
                self.publish_artist_stats();
            }
        }
    }

    /// Başka bir pencere ya da menü açıkken soru gösterilmez.
    fn modal_open(&self) -> bool {
        let Some(ui) = self.ui() else { return true };
        ui.global::<crate::SetupState>().get_active()
            || ui.global::<crate::SetupState>().get_waiting()
            || self.dialog.is_some()
            || ui.global::<DialogState>().get_open()
            || ui.global::<PaletteState>().get_open()
            || ui.global::<MenuState>().get_open()
            || ui.global::<FeedbackState>().get_open()
            || ui.global::<crate::ImportState>().get_open()
    }

    /// Açılıştan kısa süre sonra ve sonra dakikada bir: gösterilecek tek seferlik soru var mı.
    fn start_prompt_timer(&self) {
        self.prompt_timer
            .start(slint::TimerMode::Repeated, Duration::from_secs(20), || {
                with_pages(|p| p.prompt_tick())
            });
    }

    fn prompt_tick(&mut self) {
        if self.prompt_job || self.modal_open() {
            return;
        }
        // Çökme raporu sorusu diğer sorulardan önce gelir.
        if !self.crash_pending.is_empty() {
            self.ask_crash_reports();
            return;
        }
        self.prompt_job = true;
        self.refresh_feedback_offline();
        let age = self.session_start.elapsed();
        self.store(move |st| {
            let now = flowy_store::unix_now_ms() / 1000;
            let prompt = super::prompts::next_prompt(st, now, age);
            post_pages(move |p| {
                p.prompt_job = false;
                p.prompt_decided(prompt);
            });
        });
    }

    fn prompt_decided(&mut self, prompt: super::prompts::Prompt) {
        use super::prompts::Prompt;
        if self.modal_open() {
            return;
        }
        match prompt {
            Prompt::None => {}
            Prompt::Feedback => self.open_feedback(true),
            Prompt::CounterConsent => {
                self.open_dialog(
                    DialogCtx::CounterConsent,
                    t("Flowy dinlenme sayacına katkıda bulunmak ister misin?"),
                    t("Katılırsan sanatçı ve varsa şarkı kimliği gönderilir. Hesabın gönderilmez. IP adresin hız sınırı için kullanılır, sayaç veritabanına yazılmaz. Yanıt vermezsen kapalı kalır."),
                    false,
                    "",
                    t("Evet, katıl"),
                    false,
                );
                if let Some(ui) = self.ui() {
                    ui.global::<DialogState>()
                        .set_cancel_label(t("Hayır").into());
                }
            }
        }
    }

    // --- Çalan şarkının dinlenme sayıları ---

    /// "YouTube · Flowy · Sen" satırı: YouTube sayısı şarkıyla gelir, kişisel sayı yerel
    /// geçmişten, Flowy sayısı onaydan sonra ve yalnız çevrimiçi/gizli olmayan oturumda ağdan.
    fn start_now_stats(&mut self, track: Option<&Track>) {
        self.now_stats_gen += 1;
        let gen_ = self.now_stats_gen;
        let Some(ui) = self.ui() else { return };
        let n = ui.global::<NowState>();
        n.set_stats_loading(false);
        let Some(t) = track else {
            n.set_stats_line(SharedString::new());
            return;
        };
        let youtube = t.view_count;
        n.set_stats_line(super::detail::now_stats_line(youtube, None, None).into());
        let (provider, id) = (t.provider.clone(), t.id.clone());
        let permit = if counter::is_video_id(&id) {
            counter::permit()
        } else {
            None
        };
        self.store(move |st| {
            let mine = st
                .track_play_counts(&provider, std::slice::from_ref(&id))
                .ok()
                .and_then(|m| m.get(&id).copied());
            // Without the user's consent the Flowy counter is never contacted.
            let cached = permit
                .is_some()
                .then(|| st.cache_get(&song_cache_key(&id)))
                .flatten()
                .map(|v| v.parse::<u64>().ok());
            post_pages(move |p| {
                p.now_stats_loaded(gen_, id, youtube, mine, permit, cached);
            });
        });
    }

    fn now_stats_loaded(
        &mut self,
        gen_: u64,
        id: String,
        youtube: Option<u64>,
        mine: Option<u64>,
        permit: Option<CounterPermit>,
        cached: Option<Option<u64>>,
    ) {
        if gen_ != self.now_stats_gen {
            return;
        }
        self.now_mine = mine;
        let permit = permit.filter(CounterPermit::is_current);
        self.publish_now_stats(youtube, permit.as_ref().and(cached.flatten()), false);
        let Some(permit) = permit else { return };
        if cached.is_some() || self.handle.as_ref().is_some_and(|h| h.known_offline()) {
            return;
        }
        let Some(meta) = self.meta.clone() else {
            return;
        };
        self.publish_now_stats(youtube, None, true);
        meta.spawn(async move {
            let res = counter::song_counts(&permit, std::slice::from_ref(&id)).await;
            // Songs without any listen are absent: that is a known zero.
            let total = res.ok().map(|m| m.get(&id).map_or(0, |c| c.total));
            post_pages(move |p| {
                if permit.is_current() {
                    p.now_stats_fetched(gen_, id, youtube, total);
                }
            });
        });
    }

    fn now_stats_fetched(
        &mut self,
        gen_: u64,
        id: String,
        youtube: Option<u64>,
        total: Option<u64>,
    ) {
        if let Some(n) = total {
            let key = song_cache_key(&id);
            self.store(move |st| {
                let _ = st.cache_put(&key, &n.to_string(), 600);
            });
        }
        if gen_ != self.now_stats_gen {
            return;
        }
        self.publish_now_stats(youtube, total, false);
    }

    fn publish_now_stats(&self, youtube: Option<u64>, flowy: Option<u64>, loading: bool) {
        let Some(ui) = self.ui() else { return };
        let n = ui.global::<NowState>();
        n.set_stats_loading(loading);
        n.set_stats_line(super::detail::now_stats_line(youtube, flowy, self.now_mine).into());
    }

    // --- Geri bildirim ---

    fn refresh_feedback_offline(&self) {
        let offline = self.handle.as_ref().is_some_and(|h| h.known_offline());
        if let Some(ui) = self.ui() {
            let f = ui.global::<FeedbackState>();
            if f.get_offline() != offline {
                f.set_offline(offline);
            }
        }
    }

    fn open_feedback(&mut self, prompt: bool) {
        self.refresh_feedback_offline();
        let Some(ui) = self.ui() else { return };
        let f = ui.global::<FeedbackState>();
        f.set_rating(0);
        f.set_text(SharedString::new());
        f.set_text_max(flowy_import::counter::FEEDBACK_TEXT_MAX as i32);
        f.set_sending(false);
        f.set_prompt(prompt);
        self.feedback_form.open(prompt);
        f.set_open(true);
    }

    fn close_feedback(&mut self) {
        if let Some(ui) = self.ui() {
            let f = ui.global::<FeedbackState>();
            f.set_open(false);
            f.set_sending(false);
        }
    }

    /// Sorudan kapatma ("Daha sonra", Esc, arka plan): 30 gün sonra yeniden sorulur.
    fn feedback_dismiss(&mut self, outcome: super::prompts::Outcome) {
        if self.feedback_form.close() {
            self.store(move |st| {
                super::prompts::record_outcome(st, outcome, flowy_store::unix_now_ms() / 1000);
            });
        }
        self.close_feedback();
    }

    fn feedback_submit(&mut self) {
        let Some(ui) = self.ui() else { return };
        let Some(request_id) = self.feedback_form.request_id() else {
            return;
        };
        let f = ui.global::<FeedbackState>();
        let rating = f.get_rating();
        if !super::prompts::can_submit(rating, f.get_offline(), f.get_sending()) {
            return;
        }
        let text =
            super::feedback_safe_text(&f.get_text(), flowy_import::counter::FEEDBACK_TEXT_MAX);
        f.set_sending(true);
        // Kullanıcının açık eylemi: gizli oturum ve sayaç ayarından bağımsız. Tek seferlik,
        // kuyruğa alınmaz ve yeniden denenmez.
        std::thread::spawn(move || {
            let sent = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|_| ())
                .and_then(|rt| {
                    rt.block_on(flowy_import::counter::send_feedback(
                        rating as u8,
                        &text,
                        env!("CARGO_PKG_VERSION"),
                    ))
                    .map_err(|_| ())
                });
            post_pages(move |p| p.feedback_sent(request_id, sent.is_ok()));
        });
    }

    fn feedback_sent(&mut self, request_id: u64, ok: bool) {
        if self.feedback_form.request_id() != Some(request_id) {
            return;
        }
        if let Some(ui) = self.ui() {
            ui.global::<FeedbackState>().set_sending(false);
        }
        if ok {
            self.feedback_dismiss(super::prompts::Outcome::Later);
            toast(t("Teşekkürler! Geri bildirimin gönderildi."));
        } else {
            toast(t(
                "Geri bildirim gönderilemedi. Bağlantını kontrol edip yeniden dene.",
            ));
        }
    }

    /// Kayıtlı ekolayzer ayarı için ad sorar (kaydet, yeniden adlandır) ya da silmeyi onaylatır.
    pub fn eq_preset_dialog(&mut self, action: EqPresetAction, id: &str, name: &str) {
        match action {
            EqPresetAction::Save => self.open_dialog(
                DialogCtx::SaveEqPreset,
                t("Ekolayzer ayarını kaydet"),
                t("Geçerli eğri bu adla saklanır. Aynı adlı kayıtlı ayarın üzerine yazılır."),
                true,
                "",
                t("Kaydet"),
                false,
            ),
            EqPresetAction::Rename => self.open_dialog(
                DialogCtx::RenameEqPreset(id.to_string()),
                t("Ayarı yeniden adlandır"),
                "",
                true,
                name,
                t("Kaydet"),
                false,
            ),
            EqPresetAction::Delete => {
                let body = tf(
                    "“{name}” kalıcı olarak silinecek.",
                    &[("name", &crate::pages::safe_text(name, 60))],
                );
                self.open_dialog(
                    DialogCtx::DeleteEqPreset(id.to_string()),
                    t("Ayar silinsin mi?"),
                    &body,
                    false,
                    "",
                    t("Sil"),
                    true,
                );
            }
        }
    }

    fn dialog_close(&mut self) {
        self.dialog = None;
        if let Some(ui) = self.ui() {
            let d = ui.global::<DialogState>();
            d.set_open(false);
            d.set_rows(vec_model(Vec::new()));
        }
    }

    fn dialog_confirm(&mut self, text: SharedString) {
        let Some(ctx) = self.dialog.take() else {
            return;
        };
        if matches!(
            ctx,
            DialogCtx::Note(_)
                | DialogCtx::NewTag(_)
                | DialogCtx::RenameTag(_)
                | DialogCtx::DeleteTag(_)
                | DialogCtx::ClearPersonal
        ) {
            // Boş etiket adında kutu açık kalır (bağlam geri döner).
            if let Some(keep) = self.personal_dialog_confirm(ctx, text.as_str()) {
                self.dialog = Some(keep);
            }
            return;
        }
        if matches!(
            ctx,
            DialogCtx::NewAccountPlaylist { .. } | DialogCtx::RenameAccountPlaylist(_)
        ) {
            self.account_dialog_confirm(ctx, text.as_str());
            return;
        }
        match ctx {
            DialogCtx::Tool(tool) => {
                self.tool_dialog_confirm(tool);
                return;
            }
            DialogCtx::ClearAudioCache => {
                self.dialog_close();
                self.update_audio_cache(true);
                return;
            }
            DialogCtx::ClearStats => {
                self.dialog_close();
                self.clear_stats();
                return;
            }
            DialogCtx::ResetSettings => {
                self.dialog_close();
                self.reset_settings();
                return;
            }
            DialogCtx::CounterConsent => {
                self.dialog_close();
                self.answer_counter_consent(true);
                return;
            }
            DialogCtx::DeleteDownloads => {
                self.dialog_close();
                self.delete_all_downloads();
                return;
            }
            DialogCtx::CrashReport(paths) => {
                self.crash_dialog_send(paths);
                return;
            }
            DialogCtx::BigAdd { add, tracks } => {
                self.dialog_close();
                self.apply_add_confirmed(add, tracks);
                return;
            }
            DialogCtx::TrackDetails { id } => {
                self.dialog_close();
                if super::share::copy_text(&id) {
                    toast(t("Video kimliği kopyalandı"));
                }
                return;
            }
            DialogCtx::SaveEqPreset => {
                if clean_name(&text).is_none() {
                    // Boş ad: kutu açık kalır.
                    self.dialog = Some(DialogCtx::SaveEqPreset);
                    return;
                }
                self.dialog_close();
                self.send(AppCommand::SaveEqPreset(text.to_string()));
                return;
            }
            DialogCtx::RenameEqPreset(id) => {
                if clean_name(&text).is_none() {
                    self.dialog = Some(DialogCtx::RenameEqPreset(id));
                    return;
                }
                self.dialog_close();
                self.send(AppCommand::RenameEqPreset {
                    id,
                    name: text.to_string(),
                });
                return;
            }
            DialogCtx::DeleteEqPreset(id) => {
                self.dialog_close();
                self.send(AppCommand::DeleteEqPreset(id));
                return;
            }
            _ => {}
        }
        let name = clean_name(&text);
        let needs_name = matches!(
            ctx,
            DialogCtx::NewPlaylist { .. }
                | DialogCtx::NewFolder
                | DialogCtx::NewSubfolder(_)
                | DialogCtx::NewFolderFor(_)
                | DialogCtx::Rename(_)
        );
        if needs_name && name.is_none() {
            // Boş ad: kutu açık kalır.
            self.dialog = Some(ctx);
            return;
        }
        self.dialog_close();
        let name = name.unwrap_or_default();
        let deleted_current =
            matches!(ctx, DialogCtx::Delete(n) if self.local_playlist_id() == Some(n));
        // Core's cached playlist source must be re-read after a delete or rename.
        let changed = matches!(ctx, DialogCtx::Delete(_) | DialogCtx::Rename(_));
        self.store(move |st| {
            let res = match ctx {
                // Liste ve şarkıları tek işlemde: ekleme başarısız olursa boş liste kalmaz
                // (akıllı listeyi dönüştürme, seçimden yeni liste).
                DialogCtx::NewPlaylist { add } => if add.is_empty() {
                    st.create_playlist(&name, None)
                } else {
                    st.create_playlist_with_tracks(&name, None, &add)
                }
                .map(|_| ()),
                DialogCtx::NewFolder => st.create_folder(&name, None).map(|_| ()),
                DialogCtx::NewSubfolder(parent) => {
                    st.create_folder(&name, Some(parent)).map(|_| ())
                }
                DialogCtx::NewFolderFor(n) => st
                    .create_folder(&name, None)
                    .and_then(|folder| st.move_playlist(n, Some(folder))),
                DialogCtx::Rename(n) => st.rename_playlist(n, &name),
                DialogCtx::Delete(n) => {
                    let r = st.delete_playlist(n);
                    // Yayınlanan bir listeyse paylaşılan katalog ve akışlar hemen güncellenir.
                    let _ = slint::invoke_from_event_loop(super::devices::library_scope_changed);
                    r
                }
                DialogCtx::ClearStats
                | DialogCtx::ClearAudioCache
                | DialogCtx::CounterConsent
                | DialogCtx::ResetSettings
                | DialogCtx::DeleteDownloads
                | DialogCtx::CrashReport(_)
                | DialogCtx::BigAdd { .. }
                | DialogCtx::Tool(_)
                | DialogCtx::Note(_)
                | DialogCtx::NewTag(_)
                | DialogCtx::RenameTag(_)
                | DialogCtx::DeleteTag(_)
                | DialogCtx::ClearPersonal
                | DialogCtx::TrackDetails { .. }
                | DialogCtx::NewAccountPlaylist { .. }
                | DialogCtx::RenameAccountPlaylist(_)
                | DialogCtx::SaveEqPreset
                | DialogCtx::RenameEqPreset(_)
                | DialogCtx::DeleteEqPreset(_) => Ok(()),
            };
            match res {
                Ok(()) => post_pages(move |p| {
                    if changed {
                        p.send(AppCommand::LocalPlaylistChanged);
                    }
                    p.reload_library_and_sidebar();
                    if deleted_current {
                        with_shell(|sh| sh.go_back_or(Page::Library, ""));
                        p.route_changed();
                    } else {
                        p.reload_detail();
                    }
                }),
                Err(e) => {
                    warn(format!("kütüphane işlemi başarısız: {e:#}"));
                    toast(t("İşlem tamamlanamadı"));
                }
            }
        });
    }

    // --- Beğeniler ---

    /// Beğeni kümelerini Store'dan yeniden okur (gerçek durumla uzlaştırma).
    pub fn reconcile_liked(&self) {
        self.load_liked();
    }

    fn load_liked(&self) {
        let token = self.liked_sync.begin();
        // Yazımı bitmiş dokunuşlar: sonuçlarını bu okuma görür.
        let settled = super::library::like_taps().settled();
        self.store(move |st| {
            let keys: HashSet<String> = st
                .liked()
                .unwrap_or_default()
                .iter()
                .map(track_key)
                .collect();
            // Yalnız Android: bilgisayarların beğenileri de kalbi dolu gösterir.
            // Şarkı kurmadan, sınırlı okuma (`MAX_MIRROR_LIKES`); küme tek kopya olarak
            // paylaşılır.
            let mirror: Arc<HashSet<String>> = Arc::new(if cfg!(target_os = "android") {
                super::library::mirror_like_keys(st)
            } else {
                HashSet::new()
            });
            post_pages(move |p| {
                // Okurken bir `LikedChanged` işlendiyse bu okuma eskidir: yeni olayı ezmesin,
                // olaydan sonra yeniden okunur.
                if !p.liked_sync.is_current(token) {
                    p.load_liked();
                    return;
                }
                super::library::hearts_set(&keys, Arc::clone(&mirror));
                super::library::like_taps().forget(&settled);
                p.liked = keys;
                p.liked_mirror = mirror;
                p.refresh_row_hearts();
                p.publish_queue_likes();
                p.refresh_now_heart();
                p.save_heart_changed();
                p.artist_likes_changed();
            });
        });
    }

    /// Şimdi Çalıyor kalbini yerel beğeni kümesi ile bilgisayar beğeni kümesinden yeniden
    /// hesaplar (önceki arayüz değeri geri beslenmez; PC beğenisi kalkınca kalp boşalır).
    fn refresh_now_heart(&self) {
        // Bildirim, kilit ekranı ve araba da aynı kalbi gösterir.
        crate::android_media::refresh_heart();
        let Some(ui) = self.ui() else { return };
        let st = ui.global::<crate::AppState>();
        let mut now = st.get_now();
        if now.has_track {
            let filled = self.is_hearted(now.track_key.as_str());
            if filled != now.liked {
                now.liked = filled;
                st.set_now(now);
            }
        }
    }

    /// Görünen arama ve detay satırlarının kalplerini kümelere göre yeniden hesaplar
    /// (bilgisayar eşitlemesi beğenileri ekleyip kaldırınca).
    fn refresh_row_hearts(&self) {
        let Some(ui) = self.ui() else { return };
        let upd = |m: ModelRc<TrackRow>| {
            for i in 0..m.row_count() {
                if let Some(mut r) = m.row_data(i) {
                    let filled = self.is_hearted(r.key.as_str());
                    if r.liked != filled {
                        r.liked = filled;
                        m.set_row_data(i, r);
                    }
                }
            }
        };
        upd(ui.global::<SearchState>().get_tracks());
        upd(ui.global::<DetailState>().get_tracks());
        self.artist_track_models(&ui).into_iter().for_each(upd);
        upd(ui.global::<LibraryState>().get_offline_tracks());
    }

    /// Kalp dolu mu: telefonun kendi beğenisi ya da bağlı bilgisayarın beğenisi.
    fn publish_queue_likes(&self) {
        if let Some(ui) = self.ui() {
            let pg = ui.global::<crate::Pages>();
            if let Some(tracks) = self.lists.get("queue") {
                pg.set_queue_liked(vec_model(
                    tracks
                        .iter()
                        .map(|t| self.is_hearted(&track_key(t)))
                        .collect(),
                ));
                pg.set_queue_keys(vec_model(
                    tracks
                        .iter()
                        .map(|t| SharedString::from(track_key(t)))
                        .collect(),
                ));
            }
        }
    }
    fn is_hearted(&self, key: &str) -> bool {
        super::library::like_taps()
            .wanted(key)
            .unwrap_or_else(|| self.liked.contains(key) || self.liked_mirror.contains(key))
    }

    /// Beğeni komutunu üstlenir: `true` ise çekirdeğe gönderilmez. Telefonda istek
    /// [`crate::likes`] yoluna gider. Yalnız
    /// bilgisayarın beğendiği şarkı buradan değiştirilemez; kullanıcı bilgilendirilir.
    fn pc_only_like_blocked(&mut self, cmd: &AppCommand) -> bool {
        let AppCommand::ToggleLike(tr) = cmd else {
            return false;
        };
        if crate::account_edit::likes_use_account() {
            self.like_request(tr);
            return true;
        }
        if super::library::pc_only_liked(&track_key(tr)) {
            toast(t(
                "Bu beğeni bilgisayardan geliyor; kaldırmak için bilgisayarda kaldır",
            ));
            return true;
        }
        false
    }

    /// Telefonda kalbe dokunuldu: istek o an görünen kalbin tersini taşır, kalp hemen değişir.
    /// Karar ve yazım depo iş parçacığındadır.
    pub fn like_request(&mut self, tr: &Track) {
        let key = track_key(tr);
        crate::likes::request(self.handle.clone(), tr, !self.is_hearted(&key));
        self.show_heart(&key);
    }

    /// `key` şarkısının görünen bütün kalpleri.
    pub fn show_heart(&mut self, key: &str) {
        self.set_liked_rows(key, self.is_hearted(key));
        self.publish_queue_likes();
        self.refresh_now_heart();
        self.save_heart_changed();
    }

    /// İstek hiç yazılamadı (dokunuş geri alındı).
    pub fn like_failed(&mut self, key: &str) {
        self.show_heart(key);
        toast(t("Değişiklik kaydedilemedi"));
    }

    /// Telefondaki isteğin yazımı bitti: kümeler yeniden okunur, beğeniye bağlı görünümler
    /// yenilenir.
    pub fn like_written(&mut self, key: &str, message: Option<String>) {
        if let Some(m) = message {
            toast_owned(m);
        }
        self.load_liked();
        if self.route == (Page::Playlist, super::LIKED_ROUTE.to_string()) {
            if self.is_hearted(key) {
                self.reload_detail();
            } else {
                // Satır yerinde düşer; kaydırma konumu korunur.
                self.remove_detail_row(key);
            }
        }
        self.reload_library_and_sidebar();
    }

    fn set_liked_rows(&self, key: &str, liked: bool) {
        let Some(ui) = self.ui() else { return };
        let upd = |m: ModelRc<TrackRow>| {
            for i in 0..m.row_count() {
                if let Some(mut r) = m.row_data(i)
                    && r.key.as_str() == key
                    && r.liked != liked
                {
                    r.liked = liked;
                    m.set_row_data(i, r);
                }
            }
        };
        upd(ui.global::<SearchState>().get_tracks());
        upd(ui.global::<DetailState>().get_tracks());
        self.artist_track_models(&ui).into_iter().for_each(upd);
        upd(ui.global::<LibraryState>().get_offline_tracks());
    }

    /// Açık detay listesinden `key` şarkısını çıkarır, sonraki satırların sırasını kaydırır
    /// ve başlıktaki sayıyı/süreyi günceller.
    fn remove_detail_row(&mut self, key: &str) {
        let Some(tracks) = self.lists.get_mut("detail") else {
            return;
        };
        let Some(i) = tracks.iter().position(|t| track_key(t) == key) else {
            return;
        };
        tracks.remove(i);
        let meta = super::detail::join_meta(&[
            super::detail::count_text(tracks.len()),
            super::detail::total_duration(tracks),
        ]);
        let empty = tracks.is_empty();
        let Some(ui) = self.ui() else { return };
        let d = ui.global::<DetailState>();
        let m = d.get_tracks();
        if let Some(vm) = m.as_any().downcast_ref::<VecModel<TrackRow>>()
            && i < vm.row_count()
        {
            vm.remove(i);
            for j in i..vm.row_count() {
                if let Some(mut r) = vm.row_data(j) {
                    r.number = (j + 1).to_string().into();
                    vm.set_row_data(j, r);
                }
            }
        } else {
            self.reload_detail();
            return;
        }
        d.set_meta(meta.into());
        d.set_has_album(
            self.lists
                .get("detail")
                .is_some_and(|v| v.iter().any(|t| t.album.is_some())),
        );
        if empty {
            self.reload_detail();
        }
    }

    // --- Şimdi Çalıyor ---

    fn phone_now_open(&self) -> bool {
        self.ui().is_some_and(|ui| {
            let phone = ui.global::<crate::Phone>();
            phone.get_active() && phone.get_now_open()
        })
    }

    fn phone_now_visibility(&mut self, open: bool) {
        self.panel_phone_now(open);
        if open {
            self.request_now_art();
        } else if self.route.0 != Page::NowPlaying {
            self.strip_page_art(Page::NowPlaying);
        }
    }

    fn queue_now_art(&self, url: &str, retries: u8) {
        if let Some(thumbs) = &self.thumbs
            && !thumbs.request(url, NOW_ART_PX)
            && retries > 0
        {
            let url = url.to_owned();
            slint::Timer::single_shot(Duration::from_millis(250), move || {
                with_pages(|p| {
                    if p.now_art_url == url {
                        p.queue_now_art(&url, retries - 1);
                    }
                });
            });
        }
    }

    fn request_now_art(&mut self) {
        let Some(t) = &self.now_track else { return };
        let (url, fallback) = super::now_art_urls(&t.thumbnails);
        if url.is_empty() {
            return;
        }
        let shown = self
            .ui()
            .is_some_and(|ui| ui.global::<NowState>().get_has_art());
        // Aynı şarkının kapağı zaten görünüyor (yüksek çözünürlüklü ya da yedek adresten).
        if shown && (url == self.now_art_url || fallback.as_deref() == Some(&self.now_art_url)) {
            return;
        }
        self.now_art_url = url.clone();
        self.now_art_fallback = fallback;
        self.queue_now_art(&url, 3);
    }

    fn apply_lyrics(&mut self) {
        let Some(ui) = self.ui() else { return };
        let n = ui.global::<NowState>();
        let view = self.lyrics.view().clone();
        n.set_lyrics_kind(view.kind());
        n.set_message(view.message().into());
        self.lyric_index = -1;
        n.set_current(-1);
        match view {
            LyricsView::Synced(lines) => {
                let shown: Vec<SharedString> = lines.iter().map(lyric_text).collect();
                self.reading_lines_changed(&shown);
                n.set_lines(vec_model(shown));
                n.set_plain(SharedString::new());
                n.set_plain_lines(vec_model(Vec::new()));
                self.lyric_lines = lines;
            }
            LyricsView::Plain(s) => {
                n.set_lines(vec_model(Vec::new()));
                n.set_plain(SharedString::new());
                let shown = super::plain_lyric_lines(&s);
                self.reading_lines_changed(&shown);
                n.set_plain_lines(vec_model(shown));
                self.lyric_lines.clear();
            }
            _ => {
                self.reading_lines_changed(&[]);
                n.set_lines(vec_model(Vec::new()));
                n.set_plain(SharedString::new());
                n.set_plain_lines(vec_model(Vec::new()));
                self.lyric_lines.clear();
            }
        }
        #[cfg(not(target_os = "android"))]
        crate::mini_player::reset_lyric();
        self.publish_lyric_offset();
    }

    fn publish_lyric_offset(&mut self) {
        if let Some(ui) = self.ui() {
            let n = ui.global::<NowState>();
            n.set_offset_text(offset_label(self.lyric_offset).into());
            n.set_offset_ready(self.lyric_offset_ready);
            n.set_line_times(vec_model(
                self.lyric_lines
                    .iter()
                    .map(|l| lyric_seek_position(l.start_ms, self.lyric_offset))
                    .collect(),
            ));
        }
        self.sync_lyric_position();
    }

    /// Mini oynatıcının söz satırı: oyun modunda da ilerler (ana penceredeki sözler bekler).
    #[cfg(not(target_os = "android"))]
    fn mini_lyric(&self) {
        if !crate::mini_player::is_open() {
            return;
        }
        let index = adjusted_active_line(&self.lyric_lines, self.lyric_position, self.lyric_offset);
        crate::mini_player::on_lyric(index, || {
            let line = self.lyric_lines.get(usize::try_from(index).ok()?)?;
            Some(lyric_text(line).to_string())
        });
    }

    /// Mini oynatıcı açıldı: çalan şarkının dalgası ve o anki söz satırı.
    #[cfg(not(target_os = "android"))]
    pub(crate) fn mini_opened(&mut self) {
        self.sync_peaks();
        self.mini_lyric();
    }

    /// Mini oynatıcı kapandı: dalga yalnız onun için hesaplanıyorsa bırakılır.
    #[cfg(not(target_os = "android"))]
    pub(crate) fn mini_closed(&mut self) {
        self.sync_peaks();
    }

    /// Çalan şarkı bağlantısız da çalınabilir mi (indirilmiş ya da tamamı önbellekte).
    #[cfg(not(target_os = "android"))]
    pub(crate) fn now_on_disk(&self) -> bool {
        match (&self.now_track, &self.offline_cache) {
            (Some(t), Some(cache)) => cache.lookup(t).is_some(),
            _ => false,
        }
    }

    pub(crate) fn seek_lyrics(&mut self, ms: u64) {
        self.lyric_position = ms;
        if !self.game_quiet {
            self.sync_lyric_position();
        }
    }

    fn sync_lyric_position(&mut self) {
        let index = adjusted_active_line(&self.lyric_lines, self.lyric_position, self.lyric_offset);
        let Some(ui) = self.ui() else { return };
        let n = ui.global::<NowState>();
        if index != self.lyric_index {
            self.lyric_index = index;
            n.set_current(index);
        }
        let beat = self
            .lyric_lines
            .get(index as usize)
            .and_then(|line| word_beat(line, self.lyric_position, self.lyric_offset));
        if n.get_word_timed() != beat.is_some() {
            n.set_word_timed(beat.is_some());
        }
        let beat = beat.unwrap_or_default();
        if n.get_beat() != beat {
            n.set_beat(beat);
        }
        let duration = ui.global::<AppState>().get_now().duration_ms.max(0) as u64;
        let gap = instrumental_gap(
            &self.lyric_lines,
            index,
            self.lyric_position,
            self.lyric_offset,
            duration,
        )
        .unwrap_or_default();
        if n.get_gap() != gap {
            n.set_gap(gap);
        }
    }

    // --- Enstrüman (akor) bölümü ---

    fn chords_enabled(&self) -> bool {
        self.ui()
            .is_some_and(|ui| ui.global::<SettingsState>().get_chords_panel())
    }

    fn chords_instrument(&self) -> Instrument {
        let default = self
            .ui()
            .map_or(0, |ui| ui.global::<SettingsState>().get_chords_instrument());
        self.chords.instrument_or(Instrument::from_index(default))
    }

    /// Pil tasarrufu hazır ayarında akor analizi yapılmaz.
    fn chords_battery_saver(&self) -> bool {
        self.ui()
            .is_some_and(|ui| Preset::detect(&perf_from_ui(&ui)) == Preset::Battery)
    }

    /// Şarkı başında, bölüm açılınca ve "Tekrar dene"de: çözümlemeyi ister (önbellekten; ağdan
    /// hiçbir şey indirilmez). Bölüm kapalıysa çalışan analiz iptal edilir.
    fn request_chords(&mut self) {
        self.chords_published_index = -2;
        let track = self.now_track.clone();
        let saver = self.chords_battery_saver();
        match (track, self.chords_enabled()) {
            // Yerel dosyalar için akor çözümlemesi yoktur (çözücü yalnız önbellekteki
            // YouTube sesini okur); panel nedenini söyler, çekirdeğe istek gitmez.
            (Some(t), true) if flowy_core::is_local(&t) => {
                self.send_quiet(AppCommand::AnalyzeChords(None));
                self.chords.phase = Phase::LocalTrack;
            }
            // Oyun modunda akor çözümlemesi yapılmaz; oyundan çıkınca `game_quiet` yeniden ister.
            (Some(_), true) if crate::game::ui_quiet() => {
                self.send_quiet(AppCommand::AnalyzeChords(None));
                self.chords.phase = Phase::GameMode;
            }
            (Some(_), true) if saver => {
                self.send_quiet(AppCommand::AnalyzeChords(None));
                self.chords.phase = Phase::BatterySaver;
            }
            (Some(t), true) => {
                self.chords.phase = Phase::Analyzing(0.0);
                self.send_quiet(AppCommand::AnalyzeChords(Some(t)));
            }
            _ => {
                self.send_quiet(AppCommand::AnalyzeChords(None));
                self.chords.phase = Phase::Idle;
            }
        }
        self.publish_chords();
    }

    /// Tüm Enstrüman durumunu arayüze yazar (şerit, ton, diyagram, denetimler).
    fn publish_chords(&mut self) {
        let Some(ui) = self.ui() else { return };
        let instrument = self.chords_instrument();
        let n = ui.global::<NowState>();
        n.set_chords_enabled(self.chords_enabled());
        if !self.chords_enabled() {
            n.set_panel_tab(0);
        }
        n.set_chords_state(self.chords.phase.code());
        n.set_chords_progress(match self.chords.phase {
            Phase::Analyzing(p) => p,
            _ => 0.0,
        });
        n.set_chord_instrument(instrument.index());
        n.set_chord_transpose_text(transpose_label(self.chords.transpose).into());
        n.set_chord_capo(i32::from(flowy_chords::display::effective_capo(
            instrument,
            self.chords.capo,
        )));
        n.set_chord_strip(vec_model(
            self.chords
                .strip(instrument, self.lyric_position)
                .into_iter()
                .map(SharedString::from)
                .collect(),
        ));
        n.set_chord_key_text(self.chords.key_text().into());
        self.chords_published_index = -2;
        self.chords_strip_page = self.chords.strip_page(self.lyric_position);
        self.sync_chords_position();
    }

    /// Çalma konumuna göre şerit sırası ve diyagram (yalnız akor değişince yazılır).
    fn sync_chords_position(&mut self) {
        if self.chords.strip_page(self.lyric_position) != self.chords_strip_page {
            // Konum şeridin sayfasını aştı: yeni sayfayı yaz (o da konumu eşitler).
            self.publish_chords();
            return;
        }
        let index = self.chords.index_at(self.lyric_position);
        if index == self.chords_published_index {
            return;
        }
        self.chords_published_index = index;
        let Some(ui) = self.ui() else { return };
        let d = self
            .chords
            .diagram(self.lyric_position, self.chords_instrument());
        let n = ui.global::<NowState>();
        n.set_chord_index(index);
        n.set_chord_name(d.name.into());
        n.set_chord_has_diagram(d.has);
        n.set_chord_frets(vec_model(d.frets));
        n.set_chord_base_fret(d.base_fret);
        n.set_chord_keys(vec_model(d.keys));
        n.set_chord_root_pc(d.root_pc);
    }

    fn set_chords_enabled(&mut self, on: bool) {
        if let Some(ui) = self.ui() {
            ui.global::<SettingsState>().set_chords_panel(on);
        }
        self.persist(keys::CHORDS_PANEL, on);
        self.request_chords();
    }

    fn set_chords_default_instrument(&mut self, i: i32) {
        let i = i.clamp(0, 2);
        if let Some(ui) = self.ui() {
            ui.global::<SettingsState>().set_chords_instrument(i);
        }
        self.persist(keys::CHORDS_INSTRUMENT, i as u8);
        self.chords.instrument = None;
        self.publish_chords();
    }

    fn load_lyric_offset(&mut self) {
        self.lyric_offset = 0;
        self.lyric_position = 0;
        self.lyric_offset_ready = false;
        self.lyric_track_gen = self.lyric_track_gen.wrapping_add(1);
        if self.now_key.is_empty() {
            return;
        }
        let generation = self.lyric_track_gen;
        let key = format!("lyrics.offset.{}", self.now_key);
        self.store(move |st| {
            let offset = st
                .get::<i64>(&key)
                .unwrap_or(0)
                .clamp(-MAX_OFFSET_MS, MAX_OFFSET_MS);
            post_pages(move |p| {
                if p.lyric_track_gen == generation {
                    p.lyric_offset = offset;
                    p.lyric_offset_ready = true;
                    p.publish_lyric_offset();
                }
            });
        });
    }

    fn adjust_lyric_offset(&mut self, direction: i32) {
        if !self.lyric_offset_ready || self.lyric_lines.is_empty() {
            return;
        }
        let offset = step_offset(self.lyric_offset, direction);
        self.lyric_offset = offset;
        self.publish_lyric_offset();
        let key = format!("lyrics.offset.{}", self.now_key);
        self.store(move |st| {
            if let Err(err) = st.set(&key, &offset) {
                warn(format!("söz zamanlaması kaydedilemedi: {err:#}"));
                toast(t("Söz zamanlaması kaydedilemedi"));
            }
        });
    }

    /// Çekirdek olayı (Shell uyguladıktan sonra). `with_shell` çağrılmaz.
    pub fn on_core_event(&mut self, ev: &CoreEvent) {
        self.panel_core_event(ev);
        crate::listen_together::core_event(ev);
        match ev {
            CoreEvent::NowPlaying(np) => {
                let key = np.track.as_ref().map(track_key).unwrap_or_default();
                if let Some(ui) = self.ui() {
                    ui.global::<SettingsState>()
                        .set_private_session(np.private_session);
                    ui.global::<crate::Pages>()
                        .set_playing_key(key.as_str().into());
                }
                self.sync_automatic();
                self.now_source = np.track.as_ref().and(np.source.clone());
                if let Some(ui) = self.ui() {
                    let pg = ui.global::<crate::Pages>();
                    let (kind, id) = match &self.now_source {
                        Some(QueueSource::Album(id)) => ("album", id.as_str()),
                        Some(QueueSource::Playlist(id)) if id.starts_with("local:") => {
                            ("local", &id[6..])
                        }
                        Some(QueueSource::Playlist(id)) => ("playlist", id.as_str()),
                        Some(QueueSource::Automatic(id)) => ("automatic", id.as_str()),
                        Some(QueueSource::Liked) => ("liked", ""),
                        _ => ("", ""),
                    };
                    pg.set_playing_card_kind(kind.into());
                    pg.set_playing_card_id(id.into());
                }
                self.panel_now_playing(np);
                self.now_state = np.state;
                self.sync_source_active();
                if key != self.now_key {
                    self.now_key = key;
                    self.now_track = np.track.clone();
                    if let Some(track) = &np.track {
                        self.remember_resume_point(track, np.source.as_ref());
                    }
                    self.stamp_now_rating();
                    self.start_now_stats(np.track.as_ref());
                    self.load_lyric_offset();
                    if np.track.is_some() {
                        self.lyrics.track_changed();
                    } else {
                        self.lyrics.cleared();
                    }
                    self.apply_lyrics();
                    self.chords.track_changed(&self.now_key);
                    self.request_chords();
                    self.panel_track_changed();
                    if let Some(ui) = self.ui() {
                        let n = ui.global::<NowState>();
                        n.set_has_art(false);
                        n.set_art(Image::default());
                        let al = np.track.as_ref().and_then(|t| t.album.clone());
                        n.set_album(super::ui_text(
                            al.as_ref().map(|a| a.name.as_str()).unwrap_or(""),
                        ));
                        n.set_album_id(al.as_ref().map(|a| a.id.as_str()).unwrap_or("").into());
                    }
                    self.now_art_url.clear();
                    self.now_art_fallback = None;
                    if self.route.0 == Page::NowPlaying || self.phone_now_open() {
                        self.request_now_art();
                    }
                }
            }
            CoreEvent::PlaylistChanged { playlist } => {
                // Öneri listeye eklendi: açık liste sayfası yenilenir.
                if self.route.0 == Page::Playlist && self.route.1 == *playlist {
                    self.reload_detail();
                }
            }
            CoreEvent::Lyrics(l) => {
                let defer = crate::lyric_card::should_defer_lyrics_update(
                    crate::lyric_card::selection_or_sheet_open_for(&self.now_key),
                    matches!(
                        self.lyrics.view(),
                        LyricsView::Synced(_) | LyricsView::Plain(_)
                    ),
                    l.is_some(),
                );
                if !defer {
                    self.lyrics.on_event(l.clone());
                    self.apply_lyrics();
                }
            }
            CoreEvent::Position { ms, .. } => {
                if *ms < self.lyric_position || *ms - self.lyric_position > 500 {
                    self.seek_lyrics(*ms);
                }
                self.lyric_position = *ms;
                #[cfg(not(target_os = "android"))]
                self.mini_lyric();
                if !self.game_quiet {
                    self.sync_lyric_position();
                    self.sync_chords_position();
                }
            }
            CoreEvent::Chords { key, state } => {
                if self.chords.apply_core(key, state) {
                    self.publish_chords();
                }
            }
            CoreEvent::QueueChanged { tracks, .. } => {
                self.lists.insert("queue", tracks.clone());
                self.publish_queue_likes();
                self.load_exclusions();
            }
            CoreEvent::RecommendationRejected(_) => self.automatic_changed(),
            CoreEvent::LikedChanged { key, liked } => {
                self.load_automatic();
                if *liked {
                    self.liked.insert(key.clone());
                } else {
                    self.liked.remove(key);
                }
                self.liked_sync.event();
                super::library::hearts_local_changed(key, *liked);
                // Bilgisayar da beğeniyorsa telefondaki beğeni kalksa da kalp dolu kalır ve
                // satır Beğenilenler'de durur.
                let hearted = self.is_hearted(key);
                self.set_liked_rows(key, hearted);
                self.artist_likes_changed();
                crate::android_media::refresh_heart();
                self.save_heart_changed();
                self.publish_queue_likes();
                if self.route == (Page::Playlist, super::LIKED_ROUTE.to_string()) {
                    if *liked || hearted {
                        // Eklenen ya da yalnız yerel kaydı kalkıp bilgisayar beğenisi süren
                        // şarkı: birleşik liste yeniden kurulur (sıra ve üstveri doğru olsun).
                        self.reload_detail();
                    } else {
                        // Beğeni kaldırılınca satır yerinde düşer; liste yeniden kurulmaz
                        // (kaydırma konumu korunur).
                        self.remove_detail_row(key);
                    }
                } else if !*liked
                    && self.route.0 == Page::Playlist
                    && matches!(
                        PlaylistRoute::parse(&self.route.1),
                        Some(PlaylistRoute::Smart(SmartPlaylist::ForgottenLikes))
                    )
                {
                    // Yalnız "Unutulan beğeniler" beğeniye bağlı: kaldırılan satır yerinde
                    // düşer, diğer akıllı listeler yeniden yüklenmez (kaydırma korunur).
                    self.remove_detail_row(key);
                }
                if self.route.0 == Page::Library {
                    let id = self.route.1.clone();
                    self.load_library(&id);
                }
            }
            CoreEvent::DownloadChanged(_)
            | CoreEvent::DownloadRemoved { .. }
            | CoreEvent::DownloadCollectionsChanged
            | CoreEvent::OfflineReadyChanged
            | CoreEvent::OfflineChanged(_) => {
                self.dl_core_event(ev);
                if (matches!(
                    ev,
                    CoreEvent::DownloadRemoved { .. }
                        | CoreEvent::DownloadCollectionsChanged
                        | CoreEvent::OfflineReadyChanged
                ) || matches!(ev, CoreEvent::DownloadChanged(u) if u.state == flowy_store::DownloadState::Done))
                    && self.route.0 == Page::Library
                    && self
                        .ui()
                        .is_some_and(|ui| ui.global::<LibraryState>().get_offline_only())
                {
                    self.load_offline_library();
                }
            }
            _ => {}
        }
    }

    // --- Ayarlar ---

    fn transfer_settings(&self, export: bool) {
        let tx = self.store_tx.clone();
        crate::transfer::select_file(export, "json", "Flowy - Ayarlar", move |choice| {
            let path = match choice {
                Ok(Some(path)) => path,
                Ok(None) => return,
                Err(e) => {
                    warn(e);
                    toast("Dosya seçici açılamadı");
                    return;
                }
            };
            let _ = tx.send(Box::new(move |st| {
                let result = if export {
                    crate::transfer::export_settings(&path, st)
                } else {
                    crate::transfer::import_settings(&path, st)
                };
                if let Err(e) = result {
                    let message = format!("ayar dosyası: {e:#}");
                    warn(if export {
                        message
                    } else {
                        crate::transfer::sanitize_log_message(&message)
                    });
                    toast(if export {
                        "Ayarlar dışa aktarılamadı"
                    } else {
                        "Ayarlar içe aktarılamadı. Dosyayı kontrol et."
                    });
                } else if export {
                    toast("Ayarlar dışa aktarıldı");
                } else {
                    let prefs = load_ui_prefs(st);
                    let crossfade = st.get(CROSSFADE_KEY).unwrap_or(0);
                    let normalize = st.get(NORMALIZE_KEY).unwrap_or(false);
                    let close_to_tray = st.get(keys::CLOSE_TO_TRAY).unwrap_or(false);
                    let hotkeys = st.get(keys::GLOBAL_HOTKEYS).unwrap_or(false);
                    let sponsorblock = st.get(flowy_core::SPONSORBLOCK_KEY).unwrap_or(false);
                    let bar_index = crate::titlebar::BarStyle::index_of(
                        crate::titlebar::BarStyle::from_setting(
                            st.get::<String>(keys::TITLEBAR).as_deref(),
                        ),
                    );
                    post_pages(move |p| {
                        let Some(ui) = p.ui() else { return };
                        apply_ui_prefs(&ui, &prefs);
                        p.sync_automatic();
                        p.art.set_limit(prefs.perf.image_cache.ui_bytes());
                        with_shell(|sh| {
                            sh.set_image_disk_limit(prefs.perf.image_cache.disk_bytes());
                            sh.set_prefs(shell_prefs(
                                &prefs,
                                ui.global::<Settings>().get_light_mode(),
                            ));
                        });
                        p.set_backdrop_live(&ui, prefs.perf.backdrop);
                        p.set_titlebar_live(&ui, bar_index);
                        let s = ui.global::<SettingsState>();
                        s.set_crossfade(crossfade as f32 / 1000.0);
                        s.set_crossfade_text(crossfade_label(crossfade).into());
                        s.set_normalize(normalize);
                        p.send(AppCommand::SetCrossfadeMs(crossfade));
                        p.send(AppCommand::SetNormalize(normalize));
                        p.send(AppCommand::SetSponsorBlock(sponsorblock));
                        p.send(AppCommand::SetPreload(
                            prefs.perf.effective_preload_mode(crate::game::engaged()),
                        ));
                        p.publish_chords();
                        p.sync_readings();
                        p.request_chords();
                        // Ses (ekolayzer, sessizliği atla, uyku solması) çekirdekte durur; ana
                        // sayfa, gizlilik ve oyun modu anahtarları kullanıldıkça depodan
                        // okunur, sayfa değerleri de şimdi tazelenir.
                        p.send(AppCommand::ReloadAudioSettings);
                        // Tepsi, genel kısayollar ve önbellek sınırı açılışta okunduğu için
                        // içe aktarmada ayrıca uygulanır (medya denetimleri yeniden başlatınca).
                        crate::window::set_close_to_tray(close_to_tray);
                        crate::window::set_global_hotkeys(hotkeys);
                        p.send(AppCommand::EnforceCacheLimit);
                        p.load_settings();
                        // Akıllı listelerin kitaplıkta görünmesi ayarı da gelmiş olabilir.
                        p.reload_library_and_sidebar();
                        toast("Ayarlar içe aktarıldı");
                    });
                }
            }));
        });
    }

    fn update_audio_cache(&self, clear: bool) {
        let Some(h) = self.handle.clone() else {
            toast("Oynatıcı henüz hazır değil");
            return;
        };
        let (tx, rx) = crossbeam_channel::bounded(1);
        h.send(AppCommand::UpdateCacheAndReport { clear, reply: tx });
        std::thread::spawn(move || {
            if let Ok(bytes) = rx.recv_timeout(std::time::Duration::from_secs(10)) {
                post_pages(move |p| {
                    if let Some(ui) = p.ui() {
                        ui.global::<SettingsState>()
                            .set_audio_cache_used(format_bytes(bytes).into());
                    }
                });
            } else {
                toast("Ses önbelleği güncellenemedi");
            }
        });
    }

    fn load_settings(&self) {
        self.load_auto_download_settings();
        self.refresh_cache_size();
        super::local_music::reload_prefs();
        self.store(move |st| {
            let crossfade: u32 = st.get(CROSSFADE_KEY).unwrap_or(0);
            let normalize: bool = st.get(NORMALIZE_KEY).unwrap_or(false);
            let personalize: bool = st
                .get(flowy_core::SEARCH_PERSONALIZE_KEY)
                .unwrap_or(flowy_core::SEARCH_PERSONALIZE_DEFAULT);
            let light: bool = st.get(keys::LIGHT_MODE).unwrap_or(false);
            let gl_failed: bool = st.get(keys::GL_FAILED).unwrap_or(false);
            let stats = st.stats_enabled();
            let auto_radio = st.get(flowy_core::AUTO_RADIO_KEY).unwrap_or(false);
            let sponsorblock = st.get(flowy_core::SPONSORBLOCK_KEY).unwrap_or(false);
            let close_to_tray = st.get(keys::CLOSE_TO_TRAY).unwrap_or(false);
            let global_hotkeys = st.get(keys::GLOBAL_HOTKEYS).unwrap_or(false);
            let share_file_export = st.get(keys::SHARE_FILE_EXPORT).unwrap_or(false);
            let prefetch = super::settings::prefetch_index(
                st.get::<String>(flowy_store::CACHE_PREFETCH_KEY).as_deref(),
            );
            let limit = st
                .get(flowy_store::CACHE_MAX_BYTES_KEY)
                .unwrap_or(flowy_store::CACHE_MAX_BYTES_DEFAULT);
            let cached_bytes = st.audio_cache_usage().cached_bytes;
            let index = AUDIO_CACHE_PRESETS
                .iter()
                .enumerate()
                .min_by_key(|(_, n)| n.abs_diff(limit))
                .map_or(2, |(i, _)| i as i32);
            let home_generic: bool = st.get(keys::HOME_SHOW_GENERIC).unwrap_or(false);
            let home_personal: bool = st.get(keys::HOME_PERSONALIZE).unwrap_or(true);
            post_pages(move |p| {
                let Some(ui) = p.ui() else { return };
                let s = ui.global::<SettingsState>();
                s.set_crossfade((crossfade / 1000) as f32);
                s.set_crossfade_text(crossfade_label(crossfade).into());
                s.set_normalize(normalize);
                s.set_search_personalize(personalize);
                s.set_light_mode(light);
                s.set_gl_failed(gl_failed);
                s.set_stats(stats);
                s.set_auto_radio(auto_radio);
                s.set_sponsorblock(sponsorblock);
                s.set_close_to_tray(close_to_tray);
                s.set_global_hotkeys(global_hotkeys);
                s.set_share_file_export(share_file_export);
                crate::pages::share_file::set_export_enabled(share_file_export);
                s.set_audio_prefetch_mode(prefetch);
                s.set_audio_cache_index(index);
                s.set_audio_cache_used(format_bytes(cached_bytes).into());
                s.set_home_generic(home_generic);
                s.set_home_personalize(home_personal);
                s.set_version(env!("CARGO_PKG_VERSION").into());
            });
        });
        self.load_hidden_artists();
        self.load_blocked_tracks();
    }

    /// Hazır ayarı uygular: alt ayarları yazar, kaydeder ve hepsini hemen uygular (pencere
    /// zemini ve görsel önbelleğin disk sınırı dahil); yeniden başlatma gerekmez.
    fn apply_preset(&mut self, preset: Preset) {
        let Some(ui) = self.ui() else { return };
        let Some(v) = preset.values() else {
            // "Özel": ayrıntılı ayarlarda hareket kategorisi açılır.
            let s = ui.global::<SettingsState>();
            s.set_query(SharedString::new());
            s.set_searching(false);
            s.set_category(1);
            return;
        };
        let old = super::settings::perf_from_ui(&ui);
        *self.batch.borrow_mut() = Some(Vec::new());
        self.set_motion_level(v.motion);
        ui.global::<Settings>().set_transparency(v.transparency);
        self.persist(keys::TRANSPARENCY, v.transparency);
        if old.backdrop != v.backdrop {
            self.set_backdrop_live(&ui, v.backdrop);
        }
        // Hep yazılır: kayıtsız zemin eski "Dengeli" seçimi sanılıp Mica'ya dönmesin.
        self.persist(keys::BACKDROP, backdrop_value(v.backdrop).to_string());
        self.set_cover_bg(v.cover_background);
        self.set_image_cache(v.image_cache);
        self.set_preload(v.preload);
        let entries = self.batch.borrow_mut().take().unwrap_or_default();
        self.store(move |st| {
            let refs: Vec<(&str, serde_json::Value)> =
                entries.iter().map(|(k, v)| (*k, v.clone())).collect();
            if let Err(e) = st.set_settings(&refs) {
                warn(format!("hazır ayar kaydedilemedi: {e:#}"));
            }
        });
        self.refresh_preset(&ui);
    }

    fn refresh_preset(&mut self, ui: &AppWindow) {
        if self.batch.borrow().is_some() {
            return;
        }
        self.refresh_beat_quiet();
        let perf = perf_from_ui(ui);
        let light = ui.global::<Settings>().get_light_mode();
        ui.global::<SettingsState>()
            .set_preset(Preset::detect(&perf).index());
        self.send_quiet(AppCommand::SetPreload(
            perf.effective_preload_mode(crate::game::engaged()),
        ));
        with_shell(|sh| {
            let mut prefs = sh.prefs();
            prefs.background_px = perf.effective(light).background_px();
            sh.set_prefs(prefs);
        });
        // Pil tasarrufu hazır ayarına girilip çıkılınca açık Enstrüman bölümü de uyum sağlar.
        if self.chords_enabled()
            && self.now_track.is_some()
            && self.chords_battery_saver() != (self.chords.phase == Phase::BatterySaver)
        {
            self.request_chords();
        }
    }

    fn set_preload(&mut self, on: bool) {
        let Some(ui) = self.ui() else { return };
        ui.global::<SettingsState>().set_preload(on);
        self.persist(keys::PRELOAD, if on { "on" } else { "off" });
        self.refresh_preset(&ui);
    }

    fn set_motion_level(&mut self, level: u8) {
        let Some(ui) = self.ui() else { return };
        let follow = ui.global::<SettingsState>().get_motion_system();
        apply_motion(&ui, level, follow);
        self.persist(keys::MOTION_LEVEL, level);
        self.refresh_preset(&ui);
    }

    fn set_cover_bg(&mut self, mode: CoverBackground) {
        let Some(ui) = self.ui() else { return };
        ui.global::<SettingsState>().set_cover_bg(mode as i32);
        ui.global::<Settings>()
            .set_cover_blur(mode == CoverBackground::Blur);
        self.persist(keys::COVER_BACKGROUND, mode.stored());
        self.refresh_preset(&ui);
    }

    fn set_image_cache(&mut self, size: ImageCacheSize) {
        let Some(ui) = self.ui() else { return };
        ui.global::<SettingsState>().set_image_cache(size.index());
        self.art.set_limit(size.ui_bytes());
        // Disk sınırı hemen uygulanır; aşıldıysa en eski kapaklar silinir.
        with_shell(|sh| sh.set_image_disk_limit(size.disk_bytes()));
        self.persist(keys::IMAGE_CACHE, size.as_str().to_string());
        self.refresh_preset(&ui);
    }

    fn search_settings(&self, q: &str) {
        let Some(ui) = self.ui() else { return };
        let mut hits = crate::prefs::search(q);
        let theme = ui.global::<crate::Theme>();
        hits.retain(|h| theme.invoke_setting_visible(h.id.into()));
        let s = ui.global::<SettingsState>();
        if s.get_query().as_str() != q {
            s.set_query(q.into());
        }
        s.set_searching(!q.trim().is_empty());
        s.set_hits(crate::prefs::hits_string(&hits).into());
        s.set_hit_count(hits.len() as i32);
        s.set_first_hit(hits.first().map(|h| h.id).unwrap_or("").into());
    }

    /// Görünüm ve davranış ayarlarını varsayılana döndürür (kütüphane ve geçmiş korunur).
    fn reset_settings(&mut self) {
        self.store(|st| {
            if let Err(e) = keys::reset_preferences(st) {
                warn(format!("ayarlar sıfırlanamadı: {e:#}"));
                toast(t("Ayarlar sıfırlanamadı"));
                return;
            }
            let prefs = load_ui_prefs(st);
            let light: bool = st.get(keys::LIGHT_MODE).unwrap_or(false);
            let gl_failed: bool = st.get(keys::GL_FAILED).unwrap_or(false);
            let game = crate::game::Config::load(st);
            post_pages(move |p| {
                let Some(ui) = p.ui() else { return };
                let shown = game.clone();
                crate::game::update_config(move |c| *c = game);
                p.show_game_config(&shown);
                p.set_crash_pref(crate::reports::CrashPref::Ask, false);
                apply_ui_prefs(&ui, &prefs);
                p.sync_automatic();
                // Kenar çubuğu sanatçıları ayarı varsayılana (açık) döndü.
                p.reload_library_and_sidebar();
                // Akor paneli varsayılana (kapalı) döndü: çekirdekteki çözümleme durur, panel
                // ve oturum enstrüman seçimi ayarlarla eşleşir.
                p.sync_readings();
                p.chords.reset_to_prefs();
                p.request_chords();
                p.art.set_limit(prefs.perf.image_cache.ui_bytes());
                with_shell(|sh| sh.set_image_disk_limit(prefs.perf.image_cache.disk_bytes()));
                p.set_backdrop_live(&ui, prefs.perf.backdrop);
                p.set_titlebar_live(&ui, 0);
                let sp = shell_prefs(&prefs, ui.global::<Settings>().get_light_mode());
                with_shell(|sh| sh.set_prefs(sp));
                p.send(AppCommand::SetCrossfadeMs(0));
                p.send(AppCommand::SetNormalize(false));
                p.send(AppCommand::SetSponsorBlock(false));
                p.send(AppCommand::SetPreload(
                    prefs.perf.effective_preload_mode(crate::game::engaged()),
                ));
                p.send(AppCommand::SetSleepTimer(None));
                if let Some(ui) = p.ui() {
                    ui.global::<SettingsState>().set_sleep(0);
                }
                // Kişiselleştirme varsayılana (açık) döner: zevk profili yeniden kurulsun.
                p.invalidate_home_taste();
                if p.home_show_generic {
                    p.home_show_generic = false;
                    p.rerender_home();
                }
                p.load_settings();
                // Hafif mod varsayılana döndüyse (gerekirse) kısa bir bekleyişten sonra yeniden
                // başlar; diğer her şey canlı uygulandı.
                p.renderer_changed(light, gl_failed);
                p.remove_sinema_background();
                toast(t("Ayarlar varsayılana döndü"));
            });
        });
    }

    fn clear_stats(&self) {
        let Some(h) = self.handle.clone() else {
            toast(t("Oynatıcı henüz hazır değil"));
            return;
        };
        // Çekirdek çalan dinlemeyi de bırakır; yanıtı UI iş parçacığını tutmadan beklenir.
        let (tx, rx) = crossbeam_channel::bounded(1);
        h.send(AppCommand::ClearStats(tx));
        let _ = std::thread::Builder::new()
            .name("flowy-clear-stats".into())
            .spawn(
                move || match rx.recv_timeout(std::time::Duration::from_secs(10)) {
                    Ok(true) => {
                        // Sanatçı sayfası ziyaretleri de istatistiktir: kenar çubuğu
                        // sanatçıları geçmişle birlikte sıfırlanır.
                        post_pages(|p| {
                            p.store(|st| {
                                crate::lan_live::note_undeleted_backup(st);
                                if let Err(e) =
                                    st.remove_settings(&[crate::pages::sidebar_artists::VISITS_KEY])
                                {
                                    warn(format!("ziyaretler temizlenemedi: {e:#}"));
                                }
                                post_pages(|p| {
                                    p.reload_library_and_sidebar();
                                    p.automatic_changed();
                                    if p.is_smart_playlist_route() {
                                        p.reload_detail();
                                    }
                                });
                            });
                        });
                        toast(t("Dinleme istatistikleri temizlendi"))
                    }
                    _ => {
                        warn("istatistikler temizlenemedi".to_string());
                        toast(t("Dinleme istatistikleri temizlenemedi"));
                    }
                },
            );
    }

    fn open_data_folder(&self) {
        let opened = self
            .data_dir
            .as_deref()
            .is_some_and(crate::window::open_folder);
        if !opened {
            toast(t("Veri klasörü açılamadı"));
        }
    }

    fn refresh_cache_size(&self) {
        let dir = self.images_dir.clone();
        let _ = std::thread::Builder::new()
            .name("flowy-cache-size".into())
            .spawn(move || {
                let size = dir_size(&dir);
                post_pages(move |p| {
                    if let Some(ui) = p.ui() {
                        ui.global::<SettingsState>()
                            .set_cache_text(format_bytes(size).into());
                    }
                });
            });
    }

    fn persist<T: serde::Serialize + Send + 'static>(&self, key: &'static str, v: T) {
        if let Some(batch) = self.batch.borrow_mut().as_mut() {
            match serde_json::to_value(&v) {
                Ok(json) => batch.push((key, json)),
                Err(e) => warn(format!("ayar kaydedilemedi ({key}): {e:#}")),
            }
            return;
        }
        self.store(move |st| {
            if let Err(e) = st.set(key, &v) {
                warn(format!("ayar kaydedilemedi ({key}): {e:#}"));
            }
        });
    }

    /// Pencere zemini çalışırken değişir (yeniden başlatma yok).
    fn set_backdrop_live(&mut self, ui: &AppWindow, index: i32) {
        if cfg!(target_os = "linux") {
            return;
        }
        ui.global::<SettingsState>().set_backdrop(index);
        let kind = Backdrop::parse(backdrop_value(index));
        let light = ui.global::<Settings>().get_light_mode()
            || ui.global::<SettingsState>().get_light_mode();
        if light {
            // Hafif mod (yazılım çizimi) zemin efektini kullanmaz.
            return;
        }
        let transparent = match crate::window::apply_backdrop_live(ui.window(), kind) {
            BackdropResult::Applied => {
                ui.global::<SettingsState>().set_backdrop_failed(false);
                kind != Backdrop::None
            }
            BackdropResult::NotReady => false,
            BackdropResult::Failed(e) => {
                warn(format!("pencere zemini uygulanamadı: {e}"));
                ui.global::<SettingsState>().set_backdrop_failed(true);
                false
            }
        };
        ui.global::<Settings>().set_backdrop_active(transparent);
    }

    /// Üst bar stili çalışırken değişir: 0 Flowy, 1 Windows başlık çubuğu, 2 Minimal, 3 macOS tarzı.
    fn set_titlebar_live(&mut self, ui: &AppWindow, index: i32) {
        if cfg!(target_os = "linux") {
            return;
        }
        ui.global::<SettingsState>().set_titlebar(index);
        crate::titlebar::apply_live(ui, crate::titlebar::BarStyle::from_index(index));
    }

    /// Çizim arka ucu (hafif mod / OpenGL) ayarı değişti. Yalnız bu ayar yeniden başlatma ister:
    /// hiçbir şey sorulmaz, değişiklikten 600 ms sonra (ardışık basışlar tek sayılır, eski değere
    /// dönülürse hiç) uygulama kendini yeniden başlatır.
    fn renderer_changed(&mut self, light: bool, gl_failed: bool) {
        self.restart_gate
            .change(light || gl_failed, self.restart_clock.elapsed());
        if !self.restart_gate.pending() {
            self.restart_timer.stop();
            return;
        }
        self.restart_timer.start(
            slint::TimerMode::SingleShot,
            crate::restart::RESTART_DEBOUNCE,
            || with_pages(|p| p.fire_restart()),
        );
    }

    fn fire_restart(&mut self) {
        if !self.restart_gate.due(self.restart_clock.elapsed()) {
            return;
        }
        let Some(ui) = self.ui() else { return };
        toast(t("Yeniden başlatılıyor…"));
        ui.global::<SettingsState>().invoke_restart();
    }

    /// Açılışta çalışan çizim arka ucu (hafif mod ya da OpenGL geri düşüşü = yazılım).
    pub fn set_renderer_baseline(&mut self, software: bool) {
        self.restart_gate = crate::restart::RestartGate::new(software);
    }

    fn clear_cache(&self) {
        let dir = self.images_dir.clone();
        self.store(move |st| {
            if let Err(e) = st.cache_clear() {
                warn(format!("önbellek temizlenemedi: {e:#}"));
            }
            // Dosya silme ve boyut sayımı uzun sürebilir: depo iş parçacığını tutmasın.
            let _ = std::thread::Builder::new()
                .name("flowy-cache-clear".into())
                .spawn(move || {
                    let freed = clear_dir(&dir);
                    let size = dir_size(&dir);
                    let freed = format_bytes(freed);
                    toast_owned(tf("Önbellek temizlendi ({size})", &[("size", &freed)]));
                    post_pages(move |p| {
                        if let Some(ui) = p.ui() {
                            ui.global::<SettingsState>()
                                .set_cache_text(format_bytes(size).into());
                        }
                    });
                });
        });
    }
}

/// Uygulamayı aynı bağımsız değişkenlerle yeniden başlatır (`--software-fallback` ve
/// `--demo-play` hariç) ve bu süreci kapatır. Yeni süreç açılamazsa pencere açık kalır.
pub fn restart_app() {
    // "Kapatınca kur" bekliyorsa kurulum şimdi yapılır ve yardımcı uygulamayı yeniden açar.
    if crate::update::restart_via_installer() {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        toast(t("Yeniden başlatılamadı"));
        return;
    };
    let mut args = Vec::new();
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        if a == crate::backend::SOFTWARE_FALLBACK_FLAG {
            continue;
        }
        if a == "--demo-play" || a == "--demo-route" {
            it.next();
            continue;
        }
        args.push(a);
    }
    // Yeni süreç eski pid'in bitmesini bekleyip kilidi alır (restart.rs).
    let mut resume = false;
    with_shell(|sh| resume = sh.is_playing());
    let args = crate::restart::relaunch_args(args, std::process::id(), resume);
    // Yeni süreç hemen açılır ama `--yeniden-baslat <pid>` ile bu sürecin bitmesini bekler:
    // kuyruk ve ayarlar bu süreç kapanırken yazılır, yeni süreç sonrasını okur.
    let mut child = match crate::restart::spawn(&exe, args) {
        Ok(c) => c,
        Err(e) => {
            crate::warn(format!("yeniden başlatılamadı: {e}"));
            toast(t("Yeniden başlatılamadı"));
            return;
        }
    };
    crate::restart::set_restarting(true);
    if slint::quit_event_loop().is_err() {
        crate::restart::set_restarting(false);
        // Bu süreç kapanmayacak: bekleyen yeni süreç ikinci örnek olmasın.
        let _ = child.kill();
        let _ = child.wait();
        toast(t("Yeniden başlatılamadı"));
    }
}

async fn resolve_genre_seeds(
    yt: &std::sync::Arc<flowy_ytmusic::YtMusic>,
    picked: &[SeedArtist],
    genres: &[String],
) -> Vec<SeedArtist> {
    let mut from_genres = Vec::new();
    for g in genres.iter().take(MAX_GENRE_SEARCHES) {
        let yt = yt.clone();
        let q = g.clone();
        if let Ok(v) = guarded(async move { yt.search_artists(&q).await }).await {
            from_genres.push(v);
        }
    }
    merge_seeds(picked, &from_genres)
}

fn wire(ui: &AppWindow) {
    ui.global::<crate::Drag>()
        .on_valid_target(|kind, list, target, same| {
            crate::drag::valid_target(&kind, &list, &target, same)
        });
    crate::plakci::wire(ui);
    crate::sinema::wire(ui);
    crate::flowtube::wire(ui);
    ui.global::<crate::Sinema>()
        .on_pick_background(|| with_pages(|p| p.pick_sinema_background()));
    ui.global::<crate::Sinema>()
        .on_remove_background(|| with_pages(|p| p.remove_sinema_background()));
    ui.global::<crate::Sinema>().on_radyo(|id, name| {
        with_pages(|p| p.sinema_radyo(id.as_str(), name.as_str()));
    });
    drag_ctl::wire(ui);
    enrich_ctl::wire(ui);
    artist_ctl::wire(ui);
    add_ctl::wire(ui);
    ui.global::<crate::Phone>()
        .on_now_visibility(|open| with_pages(|p| p.phone_now_visibility(open)));
    let pg = ui.global::<crate::Pages>();
    pg.on_want_art(|url, px| with_pages(|p| p.want_art(url, px, false)));
    pg.on_want_art_sticky(|url, px| with_pages(|p| p.want_art(url, px, true)));
    pg.on_play_row(|list, i, key| {
        with_pages(|p| {
            if let Ok(i) = usize::try_from(p.keyed_row(&list, i, &key)) {
                p.play_row(list.as_str(), i)
            }
        })
    });
    pg.on_row_like(|list, i, key| {
        with_pages(|p| {
            p.note_search_touch(list.as_str());
            let i = p.keyed_row(&list, i, &key);
            if let Some(t) = usize::try_from(i)
                .ok()
                .and_then(|i| p.lists.get(list.as_str()).and_then(|v| v.get(i)))
                .cloned()
            {
                let cmd = AppCommand::ToggleLike(t);
                if !p.pc_only_like_blocked(&cmd) {
                    p.send(cmd);
                }
            }
        })
    });
    pg.on_row_menu(|list, i, key, x, y| with_pages(|p| p.row_menu(list, i, &key, x, y)));
    let save = ui.global::<crate::SaveSheet>();
    // "+" aynı dokunuşta önce kalbi ister, sonra sayfayı açar. Kalp isteği olay döngüsünün
    // sonraki turuna gider; sayfa da oradan açılınca okuması istekten sonra sıraya girer.
    save.on_open_now(|| post_pages(|p| p.save_open_now()));
    save.on_open_row(|list, i, key| {
        with_pages(|p| {
            if let Ok(i) = usize::try_from(p.keyed_row(&list, i, &key)) {
                p.save_open_row(list.as_str(), i)
            }
        })
    });
    save.on_toggle(|row| with_pages(|p| p.save_toggle(row)));
    save.on_closed(|| with_pages(|p| p.save_release_art()));
    save.on_new_list(|| with_pages(|p| p.save_new_list()));
    let picker = ui.global::<crate::PlaylistPicker>();
    picker.on_open_now(|x, y| {
        with_pages(|p| {
            if let Some(track) = p.now_track.clone() {
                p.desktop_picker(vec![track], x, y, true);
            }
        })
    });
    picker.on_open_row(|list, i, key, x, y| {
        with_pages(|p| {
            p.note_search_touch(list.as_str());
            let i = p.keyed_row(&list, i, &key);
            if let Some(track) = usize::try_from(i)
                .ok()
                .and_then(|i| p.lists.get(list.as_str()).and_then(|v| v.get(i)))
                .cloned()
            {
                p.desktop_picker(vec![track], x, y, true);
            }
        })
    });
    picker.on_search(|q| with_pages(|p| p.picker_search(q.as_str())));
    picker.on_toggle(|i| with_pages(|p| p.picker_toggle(i)));
    picker.on_decide(|i| with_pages(|p| p.picker_decide(i)));
    picker.on_new_list(|| with_pages(|p| p.picker_new()));
    pg.on_now_menu(|x, y| with_pages(|p| p.now_menu(x, y)));
    pg.on_now_reject(|| with_pages(|p| p.now_reject()));
    pg.on_multi_select(|list, i, key, control, shift| {
        with_pages(|p| {
            if let Ok(i) = usize::try_from(p.keyed_row(&list, i, &key)) {
                p.select_multi(list.as_str(), Some(i), control, shift);
            }
        })
    });
    pg.on_multi_all(|list| with_pages(|p| p.select_multi(list.as_str(), None, false, false)));
    pg.on_move_row(|i, d| {
        if let Ok(i) = usize::try_from(i) {
            with_pages(|p| p.move_row(i, d));
        }
    });
    pg.on_edit_history(|queue, redo| {
        if queue {
            with_shell(|sh| sh.send(AppCommand::QueueEditHistory { redo }));
        } else {
            with_pages(|p| p.list_history(redo));
        }
    });
    pg.on_queue_menu(|i, x, y| {
        let mut tracks = None;
        if let Ok(i) = usize::try_from(i) {
            with_shell(|sh| {
                tracks = sh.queue_drag_rows(i).map(|(_, t)| t);
            });
            if let Some(tracks) = tracks {
                with_pages(|p| p.bulk_menu(tracks, Vec::new(), None, Some(i), x, y));
            }
        }
    });
    pg.on_play_card(|card| with_pages(|p| p.play_desktop_card(card)));
    pg.on_shuffle_card(|card| with_pages(|p| p.shuffle_card(card)));
    pg.on_open_card(|card| {
        with_pages(|p| {
            if card.kind.as_str() == "track" {
                if let Some((tracks, i)) = p.card_tracks.get(card.id.as_str()).cloned() {
                    p.send(AppCommand::PlayContext {
                        tracks,
                        start: i,
                        source: QueueSource::Single,
                    });
                }
            } else if let Some((page, id)) = card_route(&card.kind, &card.id) {
                if matches!(card.kind.as_str(), "artist" | "album" | "playlist") {
                    let query = p.shown_search_query();
                    p.remember_opened(&query, page, &id);
                    p.note_opened_search(&query, &card);
                }
                p.navigate(page, &id);
            }
        })
    });
    ui.global::<DetailState>()
        .on_export_menu(|x, y| with_pages(|p| p.playlist_export_menu(x, y)));
    pg.on_card_menu(|card, x, y| with_pages(|p| p.card_menu(card, x, y, false)));

    let h = ui.global::<HomeState>();
    h.on_retry(|| {
        with_pages(|p| {
            if !p.retry_core() {
                p.load_home(true);
            }
        })
    });
    h.on_toggle_genre(|i| with_pages(|p| p.toggle_genre(i)));
    h.on_seed_search(|t| with_pages(|p| p.seed_search(t)));
    h.on_pick_seed(|id| with_pages(|p| p.pick_seed(&id)));
    h.on_unpick_seed(|id| with_pages(|p| p.unpick_seed(&id)));
    h.on_finish_onboarding(|| with_pages(|p| p.finish_onboarding()));
    h.on_skip_onboarding(|| with_pages(|p| p.skip_onboarding()));

    let s = ui.global::<SearchState>();
    s.on_edited(|t| with_pages(|p| p.search_edited(t)));
    s.on_submit(|t| with_pages(|p| p.search_submit(t)));
    s.on_more(|| with_pages(|p| p.search_more()));
    s.on_remove_recent(|q| {
        with_pages(|p| {
            p.store(move |st| {
                if let Err(e) = st.remove_search(&q) {
                    warn(format!("arama geçmişi silinemedi: {e:#}"));
                }
                post_pages(|p| p.load_recent_searches());
            });
        })
    });

    s.on_remove_opened(|kind, id| {
        with_pages(|p| {
            p.store(move |st| {
                if let Err(e) = st.remove_opened_search(&kind, &id) {
                    warn(format!("arama geçmişi silinemedi: {e:#}"));
                }
                post_pages(|p| p.load_recent_searches());
            });
        })
    });

    s.on_clear_recent(|| {
        with_pages(|p| {
            p.store(|st| {
                if let Err(e) = st.clear_searches() {
                    warn(format!("arama geçmişi silinemedi: {e:#}"));
                }
                post_pages(|p| p.load_recent_searches());
            });
        })
    });

    let ps = ui.global::<PaletteState>();
    ps.on_show(|| with_pages(|p| p.palette_show()));
    ps.on_edited(|t| with_pages(|p| p.palette_edited(t)));
    ps.on_activate(|i, key| with_pages(|p| p.palette_activate(i, &key, 0)));
    ps.on_activate_mode(|i, key, mode| with_pages(|p| p.palette_activate(i, &key, mode)));
    ps.on_move(|d| with_pages(|p| p.palette_move(d)));
    ps.on_close(|| with_pages(|p| p.palette_close()));

    let l = ui.global::<LibraryState>();
    wire_list_search(ui);
    crate::places::wire(ui);
    l.on_density_committed(|n| {
        with_pages(|p| {
            let n = crate::pages::settings::library_density(n.max(0) as u32);
            p.persist(crate::pages::settings::LIBRARY_DENSITY, n);
        })
    });
    l.on_toggle_offline(|| {
        with_pages(|p| {
            if let Some(ui) = p.ui() {
                let l = ui.global::<LibraryState>();
                l.set_offline_only(!l.get_offline_only());
                p.offline_shown = None;
                p.offline_seq += 1;
                let id = p.route.1.clone();
                p.load_library(&id);
            }
        })
    });
    l.on_filter_items(|| {
        with_pages(|p| {
            let id = p.route.1.clone();
            p.load_library(&id);
        })
    });
    l.on_set_filter(|i| {
        with_pages(|p| {
            if let Some(ui) = p.ui() {
                ui.global::<LibraryState>().set_filter(i);
            }
            let id = p.route.1.clone();
            p.load_library(&id);
        })
    });
    l.on_set_sort(|i| {
        with_pages(|p| {
            if let Some(ui) = p.ui() {
                ui.global::<LibraryState>().set_sort(i);
            }
            let id = p.route.1.clone();
            p.load_library(&id);
        })
    });
    l.on_toggle_tag(|i| with_pages(|p| p.toggle_tag_filter(i)));
    l.on_clear_tags(|| with_pages(|p| p.clear_tag_filter()));
    l.on_new_playlist(|| with_pages(|p| p.new_playlist_dialog(Vec::new())));
    l.on_new_folder(|| {
        with_pages(|p| {
            // Klasörün içindeyken yeni klasör, o klasörün alt klasörü olur.
            let (ctx, title) = match p.lib_folder {
                Some(parent) => (DialogCtx::NewSubfolder(parent), t("Yeni alt klasör")),
                None => (DialogCtx::NewFolder, t("Yeni klasör")),
            };
            p.open_dialog(ctx, title, "", true, "", t("Oluştur"), false)
        })
    });
    l.on_from_liked(|| with_pages(|p| p.playlist_from_liked()));
    l.on_close_folder(|| {
        with_pages(|p| {
            // Alt klasörden bir üst klasöre, en üstten kütüphaneye döner.
            let route = p
                .lib_folder_parent
                .map(|f| format!("{FOLDER_PREFIX}{f}"))
                .unwrap_or_default();
            p.navigate(Page::Library, &route)
        })
    });

    let d = ui.global::<DetailState>();
    ui.global::<NowState>()
        .on_adjust_offset(|direction| with_pages(|p| p.adjust_lyric_offset(direction)));
    let now = ui.global::<NowState>();
    now.on_rate(|n| {
        with_pages(|p| {
            if let Some(track) = p.now_track.clone() {
                p.rate_track(track, u8::try_from(n.clamp(0, 5)).unwrap_or(0));
            }
        })
    });
    now.on_set_instrument(|i| {
        with_pages(|p| {
            p.chords.instrument = Some(Instrument::from_index(i));
            p.publish_chords();
        })
    });
    now.on_adjust_transpose(|d| {
        with_pages(|p| {
            p.chords.step_transpose(d);
            p.publish_chords();
        })
    });
    now.on_set_capo(|c| {
        with_pages(|p| {
            p.chords.set_capo(c);
            p.publish_chords();
        })
    });
    panel_ctl::wire(ui);
    reading_ctl::wire(ui);
    now.on_retry_chords(|| with_pages(|p| p.request_chords()));
    let st_chords = ui.global::<SettingsState>();
    st_chords.on_set_chords_panel(|on| with_pages(|p| p.set_chords_enabled(on)));
    st_chords.on_set_chords_instrument(|i| with_pages(|p| p.set_chords_default_instrument(i)));
    d.on_select_row(|index, control, shift| {
        with_pages(|p| {
            if let Ok(index) = usize::try_from(index) {
                let count = p.playlist_row_count();
                p.playlist_selection.click(index, count, control, shift);
                p.publish_playlist_selection();
            }
        })
    });
    d.on_select_all(|| {
        with_pages(|p| {
            let count = p.playlist_row_count();
            p.playlist_selection.select_all(count);
            p.publish_playlist_selection();
        })
    });
    d.on_clear_selection(|| with_pages(PagesCtl::clear_playlist_selection));
    d.on_delete_selection(|| with_pages(|p| p.delete_playlist_selection()));
    d.on_change_sort(|index, descending| with_pages(|p| p.change_playlist_sort(index, descending)));
    d.on_find_duplicates(|| with_pages(|p| p.find_playlist_duplicates()));
    // "Çal" karıştırmayı kapatır, "Karıştır" açar: kuyruk karıştırma kipi çekirdekte tek
    // durumdur (ayar olarak kaydedilmez), bu iki düğme bilerek onu belirler.
    d.on_play_all(|| with_pages(|p| p.play_all()));
    d.on_dl_click(|x, y| with_pages(|p| p.dl_click(x, y)));
    d.on_shuffle_all(|| {
        with_pages(|p| {
            let n = p.lists.get("detail").map(|v| v.len()).unwrap_or(0);
            if n > 0 {
                // Karıştırma açıkken çekirdek başlangıç şarkısından sonrasını karıştırır;
                // ilk şarkı da rastgele seçilir.
                p.play_list("detail", random_index(n), Some(true));
            }
        })
    });
    d.on_radio(|| {
        with_pages(|p| {
            if let Some(track) = p.lists.get("detail").and_then(|v| v.first()).cloned()
                && p.try_send(AppCommand::StartRadio(track))
            {
                toast(t("Sanatçı radyosu hazırlanıyor"));
            }
        })
    });
    d.on_toggle_pin(|| with_pages(|p| p.toggle_pin()));
    d.on_resume(|| with_pages(|p| p.resume_playlist()));
    d.on_retry(|| {
        with_pages(|p| {
            if !p.retry_core() {
                p.reload_detail();
            }
        })
    });
    d.on_rename(|| {
        with_pages(|p| {
            if let (Some((_, id)), Some(ui)) = (p.account_playlist_route(), p.ui()) {
                let title = ui.global::<DetailState>().get_title().to_string();
                p.open_dialog(
                    DialogCtx::RenameAccountPlaylist(id),
                    t("Listeyi yeniden adlandır"),
                    "",
                    true,
                    &title,
                    t("Kaydet"),
                    false,
                );
                return;
            }
            if let (Some(n), Some(ui)) = (p.local_playlist_id(), p.ui()) {
                let title = ui.global::<DetailState>().get_title().to_string();
                p.open_dialog(
                    DialogCtx::Rename(n),
                    t("Listeyi yeniden adlandır"),
                    "",
                    true,
                    &title,
                    t("Kaydet"),
                    false,
                );
            }
        })
    });
    d.on_more_menu(|x, y| {
        with_pages(|p| {
            if p.account_playlist_route().is_some() {
                p.account_list_menu(x, y);
                return;
            }
            if let (Some((kind, id)), Some(ui)) = (p.detail_card(), p.ui()) {
                let d = ui.global::<DetailState>();
                let card = CardItem {
                    kind: kind.into(),
                    id: id.into(),
                    title: d.get_title(),
                    pinned: d.get_pinned(),
                    ..Default::default()
                };
                let export = ui.global::<crate::Theme>().get_kind() == 0
                    && !ui.global::<crate::Phone>().get_enabled()
                    && p.route.0 == Page::Playlist
                    && d.get_status() == 1
                    && p.lists.contains_key("detail");
                p.card_menu(card, x, y, export);
            }
        })
    });
    d.on_delete_list(|| {
        with_pages(|p| {
            if let (Some(n), Some(ui)) = (p.local_playlist_id(), p.ui()) {
                let title = ui.global::<DetailState>().get_title();
                let body = tf("“{name}” kalıcı olarak silinecek.", &[("name", &title)]);
                p.open_dialog(
                    DialogCtx::Delete(n),
                    t("Liste silinsin mi?"),
                    &body,
                    false,
                    "",
                    t("Sil"),
                    true,
                );
            }
        })
    });

    let m = ui.global::<MenuState>();
    m.on_activate(|a| with_pages(|p| p.menu_activate(a)));
    m.on_close(|| with_pages(|p| p.close_menu()));
    m.on_open_sub(|i| with_pages(|p| p.menu_open_sub(i)));
    m.on_sub_filter(|t| with_pages(|p| p.menu_sub_filter(t.as_str())));
    m.on_key(|text| {
        let mut done = false;
        with_pages(|p| done = p.menu_key(text.as_str()));
        done
    });

    let dl = ui.global::<DialogState>();
    dl.on_edited(|t| with_pages(|p| p.dialog_edited(t.as_str())));
    dl.on_confirm(|t| with_pages(|p| p.dialog_confirm(t)));
    dl.on_cancel(|| with_pages(|p| p.dialog_cancel()));
    dl.on_link(|| with_pages(|p| p.dialog_link()));
    dl.on_toggle_row(|i| with_pages(|p| p.dialog_toggle_row(i)));
    let fb = ui.global::<FeedbackState>();
    fb.on_request(|| with_pages(|p| p.open_feedback(false)));
    fb.on_set_rating(|n| {
        with_pages(|p| {
            if let Some(ui) = p.ui() {
                ui.global::<FeedbackState>().set_rating(n.clamp(0, 5));
            }
        })
    });
    fb.on_count_points(|t| i32::try_from(super::feedback_points(&t)).unwrap_or(i32::MAX));
    fb.on_fit_points(|t, caret, max| {
        let (caret, max) = (caret.max(0) as usize, max.max(0) as usize);
        match super::feedback_fit(&t, caret, max) {
            Some((text, caret)) => FeedbackFit {
                text: text.into(),
                caret: caret as i32,
                changed: true,
            },
            None => FeedbackFit {
                text: t,
                caret: caret as i32,
                changed: false,
            },
        }
    });
    fb.on_submit(|| with_pages(|p| p.feedback_submit()));
    fb.on_cancel(|| with_pages(|p| p.feedback_dismiss(super::prompts::Outcome::Later)));
    fb.on_later(|| with_pages(|p| p.feedback_dismiss(super::prompts::Outcome::Later)));
    fb.on_never(|| with_pages(|p| p.feedback_dismiss(super::prompts::Outcome::NeverAgain)));

    let st = ui.global::<SettingsState>();
    st.on_crossfade_moved(|v| {
        with_pages(|p| {
            if let Some(ui) = p.ui() {
                let s = ui.global::<SettingsState>();
                s.set_crossfade_text(crossfade_label(crossfade_ms(v)).into());
            }
        })
    });
    st.on_crossfade_released(|v| {
        with_pages(|p| {
            let ms = crossfade_ms(v);
            if let Some(ui) = p.ui() {
                let s = ui.global::<SettingsState>();
                s.set_crossfade((ms / 1000) as f32);
                s.set_crossfade_text(crossfade_label(ms).into());
            }
            p.send(AppCommand::SetCrossfadeMs(ms));
            p.persist(CROSSFADE_KEY, ms);
        })
    });
    st.on_set_close_to_tray(|on| {
        with_pages(|p| {
            crate::window::set_close_to_tray(on);
            if let Some(ui) = p.ui() {
                ui.global::<SettingsState>().set_close_to_tray(on);
            }
            p.persist(keys::CLOSE_TO_TRAY, on);
        })
    });
    st.on_set_share_file_export(|on| {
        with_pages(|p| {
            crate::pages::share_file::set_export_enabled(on);
            if let Some(ui) = p.ui() {
                ui.global::<SettingsState>().set_share_file_export(on);
            }
            p.persist(keys::SHARE_FILE_EXPORT, on);
        })
    });
    st.on_set_global_hotkeys(|on| {
        with_pages(|p| {
            crate::window::set_global_hotkeys(on);
            if let Some(ui) = p.ui() {
                ui.global::<SettingsState>().set_global_hotkeys(on);
            }
            p.persist(keys::GLOBAL_HOTKEYS, on);
        })
    });
    st.on_set_auto_radio(|on| {
        with_pages(|p| {
            if crate::listen_together::guest_blocks(&AppCommand::SetAutoRadio(on)) {
                return;
            }
            if let Some(ui) = p.ui() {
                ui.global::<SettingsState>().set_auto_radio(on);
            }
            p.persist(flowy_core::AUTO_RADIO_KEY, on);
            p.send_quiet(AppCommand::SetAutoRadio(on));
        })
    });
    st.on_set_sponsorblock(|on| {
        with_pages(|p| {
            if let Some(ui) = p.ui() {
                ui.global::<SettingsState>().set_sponsorblock(on);
            }
            p.persist(flowy_core::SPONSORBLOCK_KEY, on);
            p.send_quiet(AppCommand::SetSponsorBlock(on));
        })
    });
    st.on_set_audio_prefetch_mode(|mode| {
        with_pages(|p| {
            let mode = mode.clamp(0, 2);
            if let Some(ui) = p.ui() {
                ui.global::<SettingsState>().set_audio_prefetch_mode(mode);
            }
            p.store(move |st| {
                let value = super::settings::prefetch_value(mode);
                if let Err(e) = st.set(flowy_store::CACHE_PREFETCH_KEY, &value) {
                    warn(format!("ayar kaydedilemedi (cache.prefetch): {e:#}"));
                }
            });
        })
    });
    st.on_set_audio_cache_index(|i| {
        with_pages(|p| {
            let Some(bytes) = AUDIO_CACHE_PRESETS.get(i as usize).copied() else {
                return;
            };
            p.store(
                move |store| match store.set(flowy_store::CACHE_MAX_BYTES_KEY, &bytes) {
                    Ok(()) => post_pages(|p| p.update_audio_cache(false)),
                    Err(err) => {
                        warn(format!("ses önbelleği sınırı kaydedilemedi: {err:#}"));
                        toast("Ses önbelleği sınırı kaydedilemedi");
                        post_pages(|p| p.load_settings());
                    }
                },
            );
        })
    });
    st.on_clear_audio_cache(|| {
        with_pages(|p| {
            p.open_dialog(
                DialogCtx::ClearAudioCache,
                "Ses önbelleği temizlensin mi?",
                "Geçici ses dosyaları kaldırılacak. İndirilen şarkılar korunur.",
                false,
                "",
                "Temizle",
                true,
            )
        })
    });
    st.on_set_normalize(|on| {
        with_pages(|p| {
            if let Some(ui) = p.ui() {
                ui.global::<SettingsState>().set_normalize(on);
            }
            p.send(AppCommand::SetNormalize(on));
            p.persist(NORMALIZE_KEY, on);
        })
    });
    st.on_set_transparency(|on| {
        with_pages(|p| {
            if let Some(ui) = p.ui() {
                ui.global::<Settings>().set_transparency(on);
                p.refresh_preset(&ui);
            }
            p.persist(keys::TRANSPARENCY, on);
        })
    });
    st.on_set_backdrop(|i| {
        with_pages(|p| {
            if let Some(ui) = p.ui() {
                p.set_backdrop_live(&ui, i);
                p.refresh_preset(&ui);
            }
            p.persist(keys::BACKDROP, backdrop_value(i).to_string());
        })
    });
    st.on_set_preload(|on| with_pages(|p| p.set_preload(on)));
    st.on_set_titlebar(|i| {
        with_pages(|p| {
            if let Some(ui) = p.ui() {
                p.set_titlebar_live(&ui, i);
            }
            p.persist(
                keys::TITLEBAR,
                crate::titlebar::BarStyle::setting(crate::titlebar::BarStyle::from_index(i))
                    .to_string(),
            );
        })
    });
    st.on_set_light_mode(|on| {
        with_pages(|p| {
            let mut gl_failed = false;
            if let Some(ui) = p.ui() {
                let st = ui.global::<SettingsState>();
                st.set_light_mode(on);
                gl_failed = st.get_gl_failed();
            }
            p.persist(keys::LIGHT_MODE, on);
            p.renderer_changed(on, gl_failed);
        })
    });
    st.on_reset_gl(|| {
        with_pages(|p| {
            let mut light = false;
            if let Some(ui) = p.ui() {
                let st = ui.global::<SettingsState>();
                st.set_gl_failed(false);
                light = st.get_light_mode();
            }
            p.persist(keys::GL_FAILED, false);
            p.renderer_changed(light, false);
        })
    });
    st.on_set_private(|on| {
        with_pages(|p| {
            if p.handle.is_none() {
                // Oynatıcı yoksa ayar uygulanamaz: anahtarı eski konumuna döndür.
                if let Some(ui) = p.ui() {
                    ui.global::<SettingsState>().set_private_session(!on);
                }
                toast(t("Oynatıcı henüz hazır değil"));
                return;
            }
            p.counter_private = on;
            if let Some(ui) = p.ui() {
                // Çekirdeğin yanıtı beklenmez: hemen ardından seçilen bir arama sonucu yazılmasın.
                ui.global::<SettingsState>().set_private_session(on);
                p.update_counter_access(ui.global::<SettingsState>().get_counter());
            }
            p.sync_automatic();
            p.send(AppCommand::SetPrivateSession(on));
            toast(if on {
                t("Gizli oturum açık: dinlediklerin geçmişe yazılmaz")
            } else {
                t("Gizli oturum kapandı")
            });
        })
    });
    st.on_set_search_personalize(|on| {
        with_pages(|p| {
            if let Some(ui) = p.ui() {
                ui.global::<SettingsState>().set_search_personalize(on);
            }
            p.persist(flowy_core::SEARCH_PERSONALIZE_KEY, on);
            if !on {
                p.store(|st| st.release_search_library());
            }
        })
    });
    st.on_set_home_generic(|on| {
        with_pages(|p| {
            if let Some(ui) = p.ui() {
                ui.global::<SettingsState>().set_home_generic(on);
            }
            p.persist(keys::HOME_SHOW_GENERIC, on);
            p.home_pref_gen += 1;
            p.home_show_generic = on;
            p.rerender_home();
        })
    });
    st.on_set_home_personalize(|on| {
        with_pages(|p| {
            if let Some(ui) = p.ui() {
                ui.global::<SettingsState>().set_home_personalize(on);
            }
            p.persist(keys::HOME_PERSONALIZE, on);
            // Zevk profili değişir: sonraki girişte ağdan yeniden kurulur.
            p.invalidate_home_taste();
        })
    });
    st.on_unblock_track(|i| {
        with_pages(|p| {
            if let Some(track) = p.blocked_tracks.get(i as usize).cloned() {
                p.set_track_block(track, false);
            }
        })
    });
    st.on_unhide_artist(|key| with_pages(|p| p.unhide_artist(key.to_string())));
    st.on_set_sleep(|i| {
        with_pages(|p| {
            if let Some(ui) = p.ui() {
                ui.global::<SettingsState>().set_sleep(i);
            }
            p.send(AppCommand::SetSleepTimer(sleep_option(i)));
        })
    });
    st.on_clear_cache(|| with_pages(|p| p.clear_cache()));
    let hints: Vec<slint::SharedString> = (0..4)
        .map(|i| crate::prefs::preset_memory_hint(Preset::from_index(i)).into())
        .collect();
    st.set_preset_memory(std::rc::Rc::new(slint::VecModel::from(hints)).into());
    st.on_set_preset(|i| with_pages(|p| p.apply_preset(Preset::from_index(i))));
    st.on_transfer_settings(|export| with_pages(|p| p.transfer_settings(export)));
    st.set_theme_picker(true);
    st.on_select_theme(|kind| {
        with_pages(|p| {
            if let Some(ui) = p.ui()
                && (kind == 3
                    || ui
                        .global::<crate::SetupState>()
                        .get_themes()
                        .iter()
                        .any(|item| item.kind == kind))
            {
                let prefs = crate::display_prefs::DisplayPrefs::switch(&ui, kind);
                p.search_settings(ui.global::<SettingsState>().get_query().as_str());
                p.persist(crate::display_prefs::KEY, prefs);
            }
        });
    });
    st.on_display_changed(|| {
        with_pages(|p| {
            if let Some(ui) = p.ui() {
                let prefs = crate::display_prefs::DisplayPrefs::from_ui(&ui);
                let visible = ui.global::<NowState>().get_lyrics_visible();
                prefs.apply(&ui);
                ui.global::<NowState>().set_lyrics_visible(visible);
                p.persist(crate::display_prefs::KEY, prefs);
            }
        })
    });
    st.on_set_motion_level(|i| with_pages(|p| p.set_motion_level(i.clamp(0, 3) as u8)));
    st.on_set_motion_system(|on| {
        with_pages(|p| {
            if let Some(ui) = p.ui() {
                let level = ui.global::<SettingsState>().get_motion_level().clamp(0, 3) as u8;
                apply_motion(&ui, level, on);
            }
            p.persist(keys::MOTION_FOLLOW_SYSTEM, on);
        })
    });
    st.on_set_cover_bg(|i| with_pages(|p| p.set_cover_bg(CoverBackground::from_index(i))));
    st.on_set_image_cache(|i| with_pages(|p| p.set_image_cache(ImageCacheSize::from_index(i))));
    st.on_set_poster_from_cover(|on| {
        with_pages(|p| {
            if let Some(ui) = p.ui() {
                ui.global::<crate::Theme>().set_poster_from_cover(on);
                p.persist(
                    crate::display_prefs::KEY,
                    crate::display_prefs::DisplayPrefs::from_ui(&ui),
                );
            }
        })
    });
    st.on_set_accent(|i| {
        with_pages(|p| {
            let value = crate::prefs::accent_setting(i);
            if let Some(ui) = p.ui() {
                ui.global::<SettingsState>()
                    .set_accent(crate::prefs::accent_index(&value));
            }
            let fixed = crate::prefs::accent_fixed(&value);
            with_shell(|sh| {
                let mut sp = sh.prefs();
                sp.accent_fixed = fixed;
                sh.set_prefs(sp);
            });
            p.persist(keys::ACCENT, value);
        })
    });
    st.on_set_text_scale(|i| {
        with_pages(|p| {
            let pct = crate::prefs::text_scale_pct(i);
            if let Some(ui) = p.ui() {
                ui.global::<SettingsState>()
                    .set_text_scale(crate::prefs::text_scale_index(pct));
                ui.global::<Settings>().set_text_scale(pct as f32 / 100.0);
            }
            p.persist(keys::TEXT_SCALE, pct);
        })
    });
    st.on_set_compact(|on| {
        with_pages(|p| {
            if let Some(ui) = p.ui() {
                ui.global::<Settings>().set_compact(on);
            }
            p.persist(keys::COMPACT, on);
        })
    });
    st.on_set_cover_round(|i| {
        with_pages(|p| {
            let r = i.clamp(0, 2);
            if let Some(ui) = p.ui() {
                ui.global::<SettingsState>().set_cover_round(r);
                ui.global::<Settings>().set_cover_round(r);
            }
            p.persist(keys::COVER_ROUND, r as u8);
        })
    });
    st.on_set_sidebar_artists(|on| {
        with_pages(|p| {
            if let Some(ui) = p.ui() {
                ui.global::<SettingsState>().set_sidebar_artists(on);
            }
            p.persist(keys::SIDEBAR_ARTISTS, on);
            // Kaydedilmesi ve kenar çubuğunun yeniden okunması aynı Store sırasındadır.
            p.reload_library_and_sidebar();
        })
    });
    st.on_set_spotify_listeners(|on| {
        with_pages(|p| {
            if let Some(ui) = p.ui() {
                ui.global::<SettingsState>().set_spotify_listeners(on);
            }
            p.persist(keys::SPOTIFY_LISTENERS, on);
        })
    });
    st.on_set_ratings(|on| with_pages(|p| p.set_ratings_setting(on)));
    st.on_rename_tag(|i| with_pages(|p| p.rename_tag_dialog(i)));
    st.on_delete_tag(|i| with_pages(|p| p.delete_tag_dialog(i)));
    st.on_clear_personal(|| with_pages(|p| p.clear_personal_dialog()));
    st.on_set_waveform(|on| {
        with_pages(|p| {
            if let Some(ui) = p.ui() {
                ui.global::<SettingsState>().set_waveform(on);
            }
            p.persist(keys::WAVEFORM, on);
            p.waveform_changed(on);
        })
    });
    st.on_set_automatic_lists(|on| with_pages(|p| p.set_automatic_enabled(on)));
    st.on_set_show_smart_playlists(|on| {
        with_pages(|p| {
            if let Some(ui) = p.ui() {
                ui.global::<SettingsState>().set_show_smart_playlists(on);
            }
            p.persist(keys::SHOW_SMART_PLAYLISTS, on);
            p.reload_library_and_sidebar();
        })
    });
    st.on_set_playlist_resume(|on| {
        with_pages(|p| {
            if let Some(ui) = p.ui() {
                ui.global::<SettingsState>().set_playlist_resume(on);
            }
            p.persist(keys::PLAYLIST_RESUME, on);
            match p.local_playlist_id() {
                Some(n) if on => p.load_resume_chip(n),
                _ => p.hide_resume_chip(),
            }
        })
    });
    st.on_set_smart_shuffle(|on| {
        with_pages(|p| {
            if let Some(ui) = p.ui() {
                ui.global::<SettingsState>().set_smart_shuffle(on);
            }
            p.persist(keys::SMART_SHUFFLE, on);
            // Kapatılırken çalan akıllı karıştırma sade karıştırmaya düşer.
            if !on
                && let Some(ui) = p.ui()
                && ui.global::<AppState>().get_now().shuffle_mode == 2
            {
                p.send(AppCommand::SetShuffleMode(flowy_core::ShuffleMode::Shuffle));
            }
        })
    });
    st.on_set_time_mode(|mode| {
        with_pages(|p| {
            let mode = mode.clamp(0, 2);
            if let Some(ui) = p.ui() {
                ui.global::<SettingsState>().set_time_mode(mode);
            }
            p.persist(keys::TIME_MODE, mode as u8);
        })
    });
    st.on_set_restore_queue(|on| {
        with_pages(|p| {
            if let Some(ui) = p.ui() {
                ui.global::<SettingsState>().set_restore_queue(on);
            }
            p.persist(keys::RESTORE_QUEUE, on);
        })
    });
    st.on_set_pause_on_mute(|on| {
        with_pages(|p| {
            if let Some(ui) = p.ui() {
                ui.global::<SettingsState>().set_pause_on_mute(on);
            }
            with_shell(|sh| {
                let mut sp = sh.prefs();
                sp.pause_on_mute = on;
                sh.set_prefs(sp);
            });
            p.persist(keys::PAUSE_ON_MUTE, on);
        })
    });
    st.on_set_visualizer(|i| {
        with_pages(|p| {
            let i = i.clamp(0, 2);
            if let Some(ui) = p.ui() {
                ui.global::<SettingsState>().set_visualizer(i);
            }
            p.persist(keys::VISUALIZER, i);
        })
    });
    st.on_set_volume_step(|i| {
        with_pages(|p| {
            let pct = crate::prefs::volume_step_pct(i);
            if let Some(ui) = p.ui() {
                ui.global::<SettingsState>()
                    .set_volume_step(crate::prefs::volume_step_index(pct));
                ui.global::<Settings>().set_volume_step(pct as f32 / 100.0);
            }
            p.persist(keys::VOLUME_STEP, pct);
        })
    });
    st.on_set_stats(|on| {
        with_pages(|p| {
            if let Some(ui) = p.ui() {
                ui.global::<SettingsState>().set_stats(on);
            }
            p.persist(flowy_store::STATS_ENABLED_KEY, on);
            p.automatic_changed();
        })
    });
    st.on_set_counter(|on| with_pages(|p| p.answer_counter_consent(on)));
    st.on_clear_stats(|| {
        with_pages(|p| {
            p.open_dialog(
                DialogCtx::ClearStats,
                t("Dinleme istatistikleri silinsin mi?"),
                t("Tüm dinleme kayıtları, en çok dinlenenler ve dinleme süreleri silinir; çalan şarkının bu ana kadarki dinlemesi de sayılmaz. Kütüphane, beğeniler ve çalma listeleri korunur. Bu işlem geri alınamaz."),
                false,
                "",
                t("Sil"),
                true,
            )
        })
    });
    wire_game_settings(&st);
    st.on_open_data_folder(|| with_pages(|p| p.open_data_folder()));
    st.on_set_dl_quality(|i| with_pages(|p| p.set_dl_quality(i)));
    st.on_set_auto_frequent(|v| {
        with_pages(|p| p.set_auto_download_setting(flowy_store::AUTO_FREQUENT_KEY, v))
    });
    st.on_set_auto_liked(|v| {
        with_pages(|p| p.set_auto_download_setting(flowy_store::AUTO_LIKED_KEY, v))
    });
    st.on_set_wifi_only(|v| {
        with_pages(|p| p.set_auto_download_setting(flowy_store::WIFI_ONLY_KEY, v))
    });
    st.on_set_auto_quota_index(|i| with_pages(|p| p.set_auto_quota(i)));
    st.on_set_wifi_quality(|i| {
        with_pages(|p| p.set_network_quality(flowy_store::WIFI_QUALITY_KEY, i))
    });
    st.on_set_mobile_quality(|i| {
        with_pages(|p| p.set_network_quality(flowy_store::MOBILE_QUALITY_KEY, i))
    });
    st.on_clear_auto_downloads(|| with_pages(|p| p.send(AppCommand::ClearAutoDownloads)));
    st.on_delete_downloads(|| with_pages(|p| p.confirm_delete_downloads()));
    st.on_open_downloads_folder(|| with_pages(|p| p.open_downloads_folder()));
    let dls = ui.global::<crate::DownloadsState>();
    dls.on_toggle_all(|| with_pages(|p| p.downloads_toggle_all()));
    dls.on_open(|i| with_pages(|p| p.downloads_open(i)));
    dls.on_remove(|i| with_pages(|p| p.downloads_remove(i)));
    st.on_reset_settings(|| {
        with_pages(|p| {
            p.open_dialog(
                DialogCtx::ResetSettings,
                t("Ayarlar varsayılana dönsün mü?"),
                t("Görünüm ve oynatma ayarları varsayılana döner. Varsa uyku zamanlayıcısı kapanır ve dinleme istatistiklerinin toplanması yeniden açılır. Kütüphane, geçmiş ve mevcut istatistikler korunur."),
                false,
                "",
                t("Varsayılana döndür"),
                true,
            )
        })
    });
    st.on_search(|q| with_pages(|p| p.search_settings(q.as_str())));
    st.on_clear_history(|| {
        with_pages(|p| {
            p.store(|st| match st.clear_history() {
                Ok(()) => {
                    crate::lan_live::note_undeleted_backup(st);
                    toast(t("Dinleme geçmişi temizlendi"));
                    // "Son çalınanlar" rafı bir sonraki ziyarette yenilensin.
                    post_pages(|p| {
                        p.home_loaded = None;
                        p.invalidate_home_taste();
                        // Çalınan albüm, sanatçı ve liste satırları da geçmişle gitti.
                        p.reload_library_and_sidebar();
                    });
                }
                Err(e) => {
                    warn(format!("geçmiş temizlenemedi: {e:#}"));
                    toast(t("Dinleme geçmişi temizlenemedi"));
                }
            });
        })
    });
}

/// `LOCAL_PREFIX` kenar çubuğu ile paylaşılır.
pub fn local_route(id: i64) -> String {
    format!("{LOCAL_PREFIX}{id}")
}

/// Ayarlar → Performans → Oyun modu.
fn wire_game_settings(st: &SettingsState<'_>) {
    st.on_set_crash_reports(|i| {
        with_pages(|p| p.set_crash_pref(crate::reports::CrashPref::from_index(i), true))
    });
    st.on_set_game_mode(|i| {
        with_pages(|p| p.change_game_config(|c| c.mode = crate::game::Mode::from_index(i)))
    });
    st.on_set_game_pause_downloads(|on| {
        with_pages(|p| p.change_game_config(|c| c.pause_downloads = on))
    });
    st.on_add_game(|| with_pages(|p| p.pick_game_exe(false)));
    st.on_add_game_exclude(|| with_pages(|p| p.pick_game_exe(true)));
    st.on_remove_game(|i| {
        with_pages(|p| {
            p.change_game_config(|c| {
                if let Ok(i) = usize::try_from(i)
                    && i < c.games.len()
                {
                    c.games.remove(i);
                }
            })
        })
    });
    st.on_remove_game_exclude(|i| {
        with_pages(|p| {
            p.change_game_config(|c| {
                if let Ok(i) = usize::try_from(i)
                    && i < c.excluded.len()
                {
                    c.excluded.remove(i);
                }
            })
        })
    });
}

/// Bağlantıdaki şarkıyı bulduran arama metni: "başlık sanatçı".
fn linked_song_query(track: &Track) -> String {
    let artist = track.artists.first().map_or("", |a| a.name.as_str());
    format!("{} {artist}", track.title).trim().to_string()
}

/// Bağlantıdaki parça listenin ilk satırı olur. Aramada aynı parça varsa o (daha zengin: albüm,
/// süre, sanatçı kimlikleri) kayıt korunur ve öne alınır; yoksa çözülen kayıt eklenir.
fn pin_first(tracks: &mut Vec<Track>, pin: Track) {
    match tracks
        .iter()
        .position(|t| t.provider == pin.provider && t.id == pin.id)
    {
        Some(i) => {
            let rich = tracks.remove(i);
            tracks.insert(0, rich);
        }
        None => tracks.insert(0, pin),
    }
}

/// Listede ve kenar çubuğunda arama: büyük/küçük harf ve Türkçe I/İ fark etmez.
fn wire_list_search(ui: &AppWindow) {
    fn matches(title: &str, rest: &str, query: &str) -> bool {
        let q = menu_ctl::fold(query);
        menu_ctl::fold(title).contains(&q) || menu_ctl::fold(rest).contains(&q)
    }
    ui.global::<LibraryState>()
        .on_sidebar_matches(|title, rest, query| matches(&title, &rest, &query));
    let weak = ui.as_weak();
    ui.global::<DetailState>().on_filter_hits(move |query, _| {
        let Some(ui) = weak.upgrade() else { return 0 };
        ui.global::<DetailState>()
            .get_tracks()
            .iter()
            .filter(|r| matches(&r.title, &format!("{} {}", r.artist, r.album), &query))
            .count() as i32
    });
}

#[cfg(all(test, not(target_os = "android")))]
mod detail_refresh_tests;

#[cfg(all(test, not(target_os = "android")))]
mod places_tests;

#[cfg(all(test, not(target_os = "android")))]
mod phone_list_tests;

#[cfg(test)]
mod lan_sort_tests;

#[cfg(test)]
mod linked_song_tests {
    use super::*;

    fn track(id: &str, title: &str, artist: &str) -> Track {
        Track {
            provider: "ytmusic".into(),
            id: id.into(),
            title: title.into(),
            artists: vec![flowy_plugin_api::ArtistRef {
                id: None,
                name: artist.into(),
            }],
            album: None,
            duration_ms: None,
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        }
    }

    #[test]
    fn linked_song_is_pinned_first_without_duplicates_and_never_plays() {
        let mut list = vec![
            track("aaaaaaaaaaa", "Başka", "X"),
            track("dQw4w9WgXcQ", "Şarkı", "Sanatçı"),
            track("bbbbbbbbbbb", "Diğer", "Y"),
        ];
        pin_first(&mut list, track("dQw4w9WgXcQ", "Şarkı", "Sanatçı"));
        let ids: Vec<_> = list.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["dQw4w9WgXcQ", "aaaaaaaaaaa", "bbbbbbbbbbb"]);
        pin_first(&mut list, track("zzzzzzzzzzz", "Yeni", "Z"));
        assert_eq!(list.len(), 4);
        assert_eq!(list[0].id, "zzzzzzzzzzz");
        assert_eq!(linked_song_query(&list[0]), "Yeni Z");
        let mut bare = list[0].clone();
        bare.artists.clear();
        assert_eq!(linked_song_query(&bare), "Yeni");
    }

    #[test]
    fn search_entry_for_the_linked_song_is_kept_richer_than_the_resolved_one() {
        let stub = track("dQw4w9WgXcQ", "Şarkı", "Sanatçı");
        let mut rich = stub.clone();
        rich.album = Some(flowy_plugin_api::AlbumRef {
            id: "MPREb_albüm".into(),
            name: "Albüm".into(),
        });
        rich.duration_ms = Some(213_000);
        let mut list = vec![track("aaaaaaaaaaa", "Başka", "X"), rich];
        pin_first(&mut list, stub);
        assert_eq!(list.len(), 2);
        assert_eq!(
            list[0].album.as_ref().map(|a| a.name.as_str()),
            Some("Albüm")
        );
        assert_eq!(list[0].duration_ms, Some(213_000));
    }

    fn ctl_on_search() -> PagesCtl {
        let (tx, _rx) = crossbeam_channel::unbounded();
        let mut p = PagesCtl::new(slint::Weak::default(), tx, PathBuf::new(), 0);
        p.route = (Page::Search, String::new());
        p
    }

    #[test]
    fn late_song_link_is_rejected_after_user_search_edit_or_more() {
        let mut p = ctl_on_search();
        p.pending_song_link = Some("dQw4w9WgXcQ".into());
        let token = p.song_link_token();
        assert!(p.song_link_valid(token));

        // Şarkı bağlantısı çözülürken kullanıcı başka arama gönderdi.
        p.search_submit("yeni sorgu".into());
        assert!(!p.song_link_valid(token));
        assert!(p.pending_song_link.is_none());

        // Arama kutusuna yeni metin yazılması da eski bağlantıyı geçersiz kılar.
        p.pending_song_link = Some("dQw4w9WgXcQ".into());
        let token2 = p.song_link_token();
        assert!(p.song_link_valid(token2));
        p.search_edited("beethoven".into());
        assert!(!p.song_link_valid(token2));
        assert!(p.pending_song_link.is_none());

        // Kutunun temizlenmesi de geçersiz kılar.
        let token3 = p.song_link_token();
        p.search_edited("".into());
        assert!(!p.song_link_valid(token3));

        // "Daha fazla göster" etkileşimi de bekleyen bağlantıyı iptal eder.
        p.pending_song_link = Some("dQw4w9WgXcQ".into());
        let token4 = p.song_link_token();
        p.search_more();
        assert!(!p.song_link_valid(token4));
        assert!(p.pending_song_link.is_none());
    }

    #[test]
    fn late_song_link_is_rejected_after_navigation_even_when_returning_to_search() {
        let mut p = ctl_on_search();
        p.pending_song_link = Some("dQw4w9WgXcQ".into());
        let token = p.song_link_token();

        p.route = (Page::Home, String::new());
        p.bump_route();
        assert!(!p.song_link_valid(token));
        assert!(p.pending_song_link.is_none());

        p.route = (Page::Search, String::new());
        p.bump_route();
        assert!(!p.song_link_valid(token));

        // Yeni bir deep link isteği önceki bağlantıyı geçersiz kılar.
        let token2 = p.song_link_token();
        assert!(p.song_link_valid(token2));
        p.cancel_song_link();
        assert!(!p.song_link_valid(token2));
    }
}

#[cfg(test)]
mod theme_search_tests {
    use super::*;

    #[test]
    fn theme_hidden_rows_leave_settings_search() {
        let ui = crate::display_prefs::tests::test_window();
        let mut p = ctl_without_search_route();
        p.ui = ui.as_weak();
        let state = ui.global::<SettingsState>();
        let theme = ui.global::<crate::Theme>();
        for (query, id) in [
            ("Vurgu rengi", "accent"),
            ("Saydamlık efektleri", "transparency"),
            ("Pencere zemini", "backdrop"),
            ("Kapak arka planı", "cover-bg"),
            ("Kapak köşeleri", "cover-round"),
            ("Arka plan renk akışı", "animations-background"),
            ("Tema", "theme-mode"),
        ] {
            let marker = format!("|{id}|");
            let mut seen = [false; 2];
            for kind in [0, 1, 2, 3, 4, 5, 7, 9] {
                theme.set_kind(kind);
                p.search_settings(query);
                let visible = theme.invoke_setting_visible(id.into());
                assert_eq!(
                    state.get_hits().contains(&marker),
                    visible,
                    "{id} kind={kind}"
                );
                seen[usize::from(visible)] = true;
            }
            // Her satır en az bir temada gizli, en az birinde görünür.
            assert_eq!(seen, [true, true], "{id}");
        }
    }

    fn ctl_without_search_route() -> PagesCtl {
        let (tx, _rx) = crossbeam_channel::unbounded();
        PagesCtl::new(slint::Weak::default(), tx, PathBuf::new(), 0)
    }
}

#[cfg(test)]
mod sidebar_art_tests {
    use super::*;

    #[test]
    fn sidebar_art_beyond_the_keep_window_is_released_farthest_first() {
        let loaded: Vec<usize> = (0..10).collect();
        assert!(far_art_rows(&loaded, 5, 10).is_empty());
        let mut drop = far_art_rows(&loaded, 5, 4);
        drop.sort_unstable();
        // 5'e en yakın dört (4, 5, 6, 3 ya da 7) kalır; kalan altısı bırakılır.
        assert_eq!(drop.len(), 6);
        assert!(!drop.contains(&5) && !drop.contains(&4) && !drop.contains(&6));
        assert!(drop.contains(&0) && drop.contains(&9));
    }
}

#[cfg(test)]
mod detail_plan_tests {
    use super::*;

    #[test]
    fn downloaded_collections_open_locally_without_waiting_for_a_network_failure() {
        // Çevrimdışı bilinen ya da ağ hazır değil: yalnız yerel (ağ gelince yeniden yüklenir).
        assert_eq!(detail_plan(true, true, false), DetailPlan::LocalOnly);
        assert_eq!(detail_plan(false, false, false), DetailPlan::LocalOnly);
        // Son ağ isteği hata verdiyse çevrimdışı olası: yerel hemen, ağ yanıtı gelirse tam görünüm.
        assert_eq!(detail_plan(false, true, true), DetailPlan::LocalThenNet);
        // Durum bilinmiyor: ağ önce (yerel geç kalırsa açılır).
        assert_eq!(detail_plan(false, true, false), DetailPlan::Net);
    }
}

#[cfg(test)]
mod home_refetch_tests {
    use super::*;

    fn ctl() -> PagesCtl {
        let (tx, _rx) = crossbeam_channel::unbounded();
        PagesCtl::new(slint::Weak::default(), tx, PathBuf::new(), 0)
    }

    #[test]
    fn taste_change_during_a_load_keeps_the_refetch_flag() {
        let mut p = ctl();
        p.home_refetch = true;
        let started = p.home_pref_gen;
        // Yükleme sürerken kişiselleştirme kapatıldı ya da geçmiş temizlendi.
        p.invalidate_home_taste();
        p.home_loaded(vec![], vec![], true, started, false, Ok(HomeRaw::default()));
        assert!(p.home_refetch, "bayat zevk profili taze sayılmamalı");
    }

    #[test]
    fn signing_out_drops_account_data_from_the_home_page() {
        let mut p = ctl();
        p.home_raw = Some(HomeRaw::default());
        p.home_loaded = Some(std::time::Instant::now());
        p.home_failed_at = Some(std::time::Instant::now());
        p.home_loading = true;
        let started = p.home_account_gen;
        p.home_account_changed();
        assert!(p.home_raw.is_none() && p.home_loaded.is_none() && p.home_failed_at.is_none());
        assert!(p.home_refetch);
        assert_ne!(
            started, p.home_account_gen,
            "eski oturumun yüklemesi atılmalı"
        );
    }

    #[test]
    fn a_picker_decision_of_the_previous_account_is_dropped() {
        let mut p = ctl();
        p.home_loading = true;
        let started = p.home_account_gen;
        // Depo yanıtı beklenirken giriş yapıldı.
        p.home_account_changed();
        p.home_needs_onboarding(started, Vec::new(), false);
        assert!(!p.home_picker && !p.home_loading);
        p.home_needs_onboarding(p.home_account_gen, Vec::new(), false);
        assert!(p.home_picker);
    }

    #[test]
    fn signing_in_again_leaves_an_untouched_picker() {
        let mut p = ctl();
        p.home_picker = true;
        p.home_picker_account = true;
        p.home_account_changed();
        assert!(super::super::home::leave_picker(
            false,
            true,
            p.home_picker_account
        ));
    }

    #[test]
    fn a_session_that_expired_during_the_home_load_reaches_the_settings() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = AppWindow::new().unwrap();
        let (tx, _rx) = crossbeam_channel::unbounded();
        let mut p = PagesCtl::new(ui.as_weak(), tx, PathBuf::new(), 0);
        let account = ui.global::<crate::AccountState>();
        account.set_web_signed_in(true);
        account.set_signed_in(true);
        assert!(p.home_fetch_current(p.home_account_gen, Default::default()));
        assert!(!account.get_web_signed_in() && !account.get_signed_in());
    }

    fn private_track() -> Track {
        Track {
            provider: "ytmusic".into(),
            id: "abcdefghij1".into(),
            title: "Gizli şarkı".into(),
            artists: vec![flowy_plugin_api::ArtistRef {
                id: None,
                name: "Gizli sanatçı".into(),
            }],
            album: None,
            duration_ms: None,
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        }
    }

    #[test]
    fn short_history_belongs_to_the_automatic_bay_after_recent_tracks() {
        use i_slint_backend_testing::{ElementQuery, mock_elapsed_time};
        i_slint_backend_testing::init_no_event_loop();
        let ui = AppWindow::new().unwrap();
        slint::select_bundled_translation("tr").unwrap();
        ui.window().set_size(slint::LogicalSize::new(1280., 800.));
        ui.global::<crate::Theme>().set_kind(1);
        ui.global::<AppState>().set_page(Page::Home);
        ui.show().unwrap();
        let (tx, _rx) = crossbeam_channel::unbounded();
        let mut p = PagesCtl::new(ui.as_weak(), tx, PathBuf::new(), 0);
        let id = flowy_core::ListId::WeeklyDiscovery;
        p.automatic.views.push(flowy_core::ListView {
            id,
            state: flowy_core::ListState::NeedMoreHistory {
                counted: 1,
                needed: 10,
            },
            title_key: id.title_key(),
            content: Default::default(),
            period: 0,
            refreshed_at_ms: None,
            refresh_failed: false,
        });
        let h = ui.global::<HomeState>();
        let shows_hint = |bay| {
            ui.global::<crate::Plakci>().set_bolme(bay);
            mock_elapsed_time(Duration::from_millis(500));
            ElementQuery::from_root(&ui)
                .match_descendants()
                .match_accessible_label(h.get_automatic_hint().as_str())
                .find_first()
                .is_some()
        };
        p.render_home(vec![private_track()], false);
        assert!(!h.get_automatic_hint().is_empty());
        assert!(!shows_hint(0));
        assert!(shows_hint(1));
        assert!(!shows_hint(2));
        p.render_home(Vec::new(), false);
        assert!(shows_hint(0));
        assert!(!shows_hint(1));
    }

    #[test]
    fn signing_in_again_removes_previous_shelves_but_refresh_keeps_them() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = AppWindow::new().unwrap();
        let (tx, _rx) = crossbeam_channel::unbounded();
        let mut p = PagesCtl::new(ui.as_weak(), tx, PathBuf::new(), 0);
        let h = ui.global::<HomeState>();
        p.route.0 = Page::Settings;
        p.home_raw = Some(HomeRaw {
            account: vec![flowy_plugin_api::HomeShelf {
                title: "Gizli raf".into(),
                items: vec![flowy_plugin_api::MediaItem::Track(private_track())],
            }],
            ..Default::default()
        });
        p.render_home(vec![], false);
        assert!(!p.home_card_artists.is_empty());
        let before = h.get_shelves().row_count();
        assert!(p.home_fetch_current(p.home_account_gen, Default::default()));
        assert_eq!(h.get_shelves().row_count(), before);
        p.home_account_changed();
        assert!(p.home_raw.is_none() && p.home_card_artists.is_empty() && p.card_tracks.is_empty());
        assert!(h.get_shelves().row_count() < before);
    }

    fn remote_playlist(account: u64, p: &mut PagesCtl) {
        let playlist = flowy_plugin_api::Playlist {
            summary: flowy_plugin_api::PlaylistSummary {
                provider: "ytmusic".into(),
                id: "PLgizli".into(),
                title: "Gizli liste".into(),
                owner: Some("Gizli sahip".into()),
                thumbnails: Vec::new(),
                track_count: None,
            },
            tracks: vec![private_track()],
        };
        p.detail_response(
            account,
            p.route_gen,
            Page::Playlist,
            "PLgizli".into(),
            Ok(RawDetail::Playlist(playlist)),
            None,
        );
    }

    #[test]
    fn a_private_list_never_outlives_its_account() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = AppWindow::new().unwrap();
        let (tx, _rx) = crossbeam_channel::unbounded();
        let mut p = PagesCtl::new(ui.as_weak(), tx, PathBuf::new(), 0);
        let d = ui.global::<DetailState>();
        p.route = (Page::Playlist, "PLgizli".to_string());
        let first = p.home_account_gen;
        remote_playlist(first, &mut p);
        assert_eq!((p.detail_cache.len(), d.get_status()), (1, 1));
        assert_eq!(p.lists["detail"].len(), 1);
        assert_eq!(d.get_subtitle(), "Gizli sahip");
        assert!(!d.get_meta().is_empty());
        // Ayarlara geçişte görünen sayfa işareti silinir, satırlar henüz durur.
        p.route = (Page::Settings, String::new());
        p.detail_shown = None;
        p.home_account_changed();
        assert!(p.detail_cache.is_empty());
        assert!(d.get_title().is_empty() && p.detail_shown.is_none());
        assert!(!p.lists.contains_key("detail"));
        assert!(d.get_subtitle().is_empty() && d.get_meta().is_empty());
        // Önceki hesabın geç gelen yanıtı.
        p.route = (Page::Playlist, "PLgizli".to_string());
        remote_playlist(first, &mut p);
        assert!(p.detail_cache.is_empty() && d.get_title().is_empty());
        remote_playlist(p.home_account_gen, &mut p);
        assert_eq!(d.get_title(), "Gizli liste");
        // Sayfa açıkken hesap değişti: eski satırlar yeni istek beklenirken kalmaz.
        p.home_account_changed();
        assert!(p.detail_cache.is_empty() && d.get_title().is_empty());
        assert_eq!(d.get_status(), 0);
    }

    #[test]
    fn flowy_lists_stay_on_screen_when_the_account_changes() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = AppWindow::new().unwrap();
        let (tx, _rx) = crossbeam_channel::unbounded();
        let mut p = PagesCtl::new(ui.as_weak(), tx, PathBuf::new(), 0);
        p.route = (Page::Playlist, crate::pages::LIKED_ROUTE.to_string());
        let vm = local_vm("Çalma listesi", "Beğenilen şarkılar", Vec::new());
        p.detail_loaded(p.route_gen, Page::Playlist, vm);
        let route_gen = p.route_gen;
        p.home_account_changed();
        assert_eq!(ui.global::<DetailState>().get_title(), "Beğenilen şarkılar");
        assert_eq!(p.route_gen, route_gen);
    }

    #[test]
    fn an_import_during_a_load_is_not_lost() {
        let mut p = ctl();
        p.route.0 = Page::Home;
        p.home_loading = true;
        p.home_library_changed();
        assert!(p.home_refetch && p.home_reload_after);
    }

    #[test]
    fn an_unchanged_load_clears_the_refetch_flag() {
        let mut p = ctl();
        p.home_refetch = true;
        let started = p.home_pref_gen;
        p.home_loaded(vec![], vec![], true, started, false, Ok(HomeRaw::default()));
        assert!(!p.home_refetch);
    }
}

/// `0..n` içinden rastgele bir sıra (karıştırırken ilk şarkı da rastgele olsun); `n` 0 ise 0.
fn random_index(n: usize) -> usize {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos() as usize)
        .checked_rem(n)
        .unwrap_or(0)
}

/// Albümde alt başlık "Tür · Yıl · Sanatçı" ya da "Sanatçı" gelir: kenar çubuğu yalnız sanatçıyı
/// ister (son parça). Öteki türlerde alt başlık saklanmaz.
fn played_subtitle(kind: &str, subtitle: &str) -> String {
    if kind != "album" {
        return String::new();
    }
    subtitle
        .rsplit(" · ")
        .next()
        .unwrap_or("")
        .trim()
        .to_string()
}

/// Bu çalma kenar çubuğunu değiştirir mi? Satır sabitlenmişse (üstte ayrı blok) ya da zaten en
/// son çalınansa hayır. Başka satırsa evet ("Son çalınanlar" sırası değişir); listede yoksa
/// albüm, uzak liste ve sanatçı için evet (yeni satır olur; silinmiş liste satır olmaz).
fn played_changes_sidebar(
    rows: &[(String, String, i32)],
    pinned: usize,
    kind: &str,
    key: &str,
) -> bool {
    // Kenar çubuğu satır türü: yerel liste "playlist", uzak liste "rplaylist".
    let row_kind = match kind {
        "local" => "playlist",
        "playlist" => "rplaylist",
        other => other,
    };
    let newest = rows.iter().map(|r| r.2).max().unwrap_or(0);
    match rows
        .iter()
        .position(|(k, id, _)| k == row_kind && id == key)
    {
        Some(i) => i >= pinned && (rows[i].2 == 0 || rows[i].2 < newest),
        None => matches!(kind, "album" | "playlist" | "artist"),
    }
}

/// Komutlar: yalnız "Karıştır" düğmesi karıştırmayı açar (`Some(true)`); satır ve "Çal" (`None`)
/// kullanıcının seçtiği karıştırma kipine dokunmaz, yalnızca bağlamı başlatır.
fn play_context_commands(
    tracks: Vec<Track>,
    start: usize,
    source: QueueSource,
    shuffle: Option<bool>,
) -> Vec<AppCommand> {
    let mut cmds = Vec::new();
    if let Some(on) = shuffle {
        cmds.push(AppCommand::SetShuffle(on));
    }
    cmds.push(AppCommand::PlayContext {
        tracks,
        start,
        source,
    });
    cmds
}

#[cfg(test)]
mod play_context_tests {
    use super::*;

    fn track(id: &str) -> Track {
        Track {
            provider: "t".into(),
            id: id.into(),
            title: id.into(),
            artists: Vec::new(),
            album: None,
            duration_ms: None,
            thumbnails: Vec::new(),
            explicit: false,
            view_count: None,
        }
    }

    #[test]
    fn play_and_row_start_leave_the_shuffle_mode_alone() {
        let cmds = play_context_commands(vec![track("a")], 0, QueueSource::Liked, None);
        assert_eq!(cmds.len(), 1);
        assert!(matches!(cmds[0], AppCommand::PlayContext { .. }));
    }

    #[test]
    fn the_shuffle_button_turns_shuffle_on_before_playing() {
        let cmds = play_context_commands(vec![track("a")], 0, QueueSource::Liked, Some(true));
        assert!(matches!(cmds[0], AppCommand::SetShuffle(true)));
        assert!(matches!(cmds[1], AppCommand::PlayContext { .. }));
    }
}

#[cfg(test)]
mod played_source_tests {
    use super::*;

    fn rows(items: &[(&str, &str, i32)]) -> Vec<(String, String, i32)> {
        items
            .iter()
            .map(|(k, id, at)| (k.to_string(), id.to_string(), *at))
            .collect()
    }

    #[test]
    fn album_subtitle_keeps_only_the_artist() {
        assert_eq!(
            played_subtitle("album", "Single · 2026 · Sanatçı"),
            "Sanatçı"
        );
        assert_eq!(played_subtitle("album", "Sanatçı"), "Sanatçı");
        assert_eq!(played_subtitle("playlist", "Ali · 12 şarkı"), "");
        assert_eq!(played_subtitle("local", "x"), "");
    }

    #[test]
    fn sidebar_refreshes_when_the_played_order_changes() {
        // 0 Beğenilenler, 1 sabitlenmiş albüm | karışık: 2 en çok dinlenen liste, 3 sanatçı,
        // 4 en son çalınan uzak liste (üçüncü alan: son çalınma sırası).
        let model = rows(&[
            ("liked", "", 0),
            ("album", "pinned", 1),
            ("playlist", "7", 3),
            ("artist", "UC1", 2),
            ("rplaylist", "PL1", 4),
        ]);
        // Zaten en son çalınan ya da sabitlenmiş: yenileme yok.
        assert!(!played_changes_sidebar(&model, 2, "playlist", "PL1"));
        assert!(!played_changes_sidebar(&model, 2, "album", "pinned"));
        // Başka satır en son çalınan olur.
        assert!(played_changes_sidebar(&model, 2, "artist", "UC1"));
        assert!(played_changes_sidebar(&model, 2, "local", "7"));
        // Yeni albüm, uzak liste ve sanatçı satır olur; silinmiş liste olmaz.
        assert!(played_changes_sidebar(&model, 2, "album", "yeni"));
        assert!(played_changes_sidebar(&model, 2, "playlist", "PL2"));
        assert!(played_changes_sidebar(&model, 2, "artist", "UC9"));
        assert!(!played_changes_sidebar(&model, 2, "local", "99"));
    }
}

#[cfg(test)]
mod audience_cache_tests {
    use super::*;

    #[test]
    fn cached_counts_distinguish_missing_from_not_found() {
        assert_eq!(cached_count(None), None);
        assert_eq!(cached_count(Some("-".into())), Some(None));
        assert_eq!(
            cached_count(Some("41200000".into())),
            Some(Some(41_200_000))
        );
    }

    #[test]
    fn a_disabled_spotify_lookup_and_cached_answers_make_no_request() {
        assert_eq!(audience_requests(true, None, None), (true, true));
        assert_eq!(audience_requests(false, None, None), (false, true));
        assert_eq!(
            audience_requests(true, Some(None), Some(None)),
            (false, false)
        );
        assert_eq!(audience_requests(true, Some(Some(5)), None), (false, true));
    }

    #[test]
    fn figures_are_cached_for_a_week_including_not_found() {
        assert_eq!(StatKind::Spotify.cache("UC1").1, 7 * 24 * 3600);
        assert_eq!(StatKind::YoutubeMonthly.cache("UC1").1, 7 * 24 * 3600);
        assert_ne!(
            StatKind::Spotify.cache("UC1").0,
            StatKind::YoutubeMonthly.cache("UC1").0
        );
        let dir = tempfile::tempdir().unwrap();
        let store = flowy_store::Store::open(&dir.path().join("t.db")).unwrap();
        let (key, ttl) = StatKind::YoutubeMonthly.cache("UC1");
        store.cache_put(&key, "-", ttl).unwrap();
        assert_eq!(cached_count(store.cache_get(&key)), Some(None));
        let (key, ttl) = StatKind::Spotify.cache("UC1");
        store.cache_put(&key, "41200000", ttl).unwrap();
        assert_eq!(cached_count(store.cache_get(&key)), Some(Some(41_200_000)));
    }
}

#[cfg(test)]
mod pick_action_tests {
    use super::*;

    /// Yerel ve bilgisayar listeleri aynı eylem kimliğini paylaşmaz; sınırda bile.
    #[test]
    fn local_and_account_pick_actions_never_collide() {
        let last_local = pick_local_action(PICK_LOCAL_MAX - 1).unwrap();
        assert!(last_local < PICK_ACCOUNT_BASE);
        assert_eq!(pick_local_action(PICK_LOCAL_MAX), None);
        assert_eq!(pick_account_action(0), Some(PICK_ACCOUNT_BASE));
        // 4801 yerel liste (eski çakışma senaryosu) artık bilgisayar listesine gitmez.
        let local = pick_local_action(4_800).unwrap();
        assert_eq!(local, PICK_BASE + 4_800);
        assert!(local < pick_account_action(0).unwrap());
        for i in [0usize, 1, 4_800, PICK_LOCAL_MAX - 1] {
            assert_ne!(pick_local_action(i), pick_account_action(0));
        }
        const { assert!(PICK_NEW < PICK_BASE && PICK_NEW_ACCOUNT < PICK_BASE) };
    }
}

#[cfg(test)]
mod list_order_wait_tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use i_slint_backend_testing::{init_no_event_loop, mock_elapsed_time};

    use super::{ORDER_RETRY, when_still};

    #[test]
    fn a_new_order_waits_until_the_drag_ends() {
        init_no_event_loop();
        let dragging = Rc::new(Cell::new(true));
        let applied = Rc::new(Cell::new(0));
        let (busy, done) = (dragging.clone(), applied.clone());
        when_still(move || busy.get(), move || done.set(done.get() + 1));
        mock_elapsed_time(ORDER_RETRY);
        mock_elapsed_time(ORDER_RETRY);
        assert_eq!(applied.get(), 0);
        dragging.set(false);
        mock_elapsed_time(ORDER_RETRY);
        mock_elapsed_time(ORDER_RETRY);
        assert_eq!(applied.get(), 1);
    }
}
