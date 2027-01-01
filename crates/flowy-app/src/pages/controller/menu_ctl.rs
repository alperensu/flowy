//! Bağlam menüsü (sağ tık, Menü tuşu, Shift+F10): kenar çubuğu satırları ve kartlar tek
//! kurucudan menü alır. Menü modeli saf (`card_menu_model`, birim testli); okumalar `Store`
//! iş parçacığında yapılır, menü ancak o okuma bitince ve hâlâ güncelse açılır (`menu_gen`).
//!
//! Kural (controller.rs): burada `with_shell` yalnız arayüz geri çağrılarından ya da
//! `post_pages` içinden çağrılır.

use flowy_core::{AppCommand, CollectionKind, DownloadState, QueueSource, track_key};
use flowy_plugin_api::{MetadataProvider, Track};
use flowy_store::{PinKind, hidden_artist_key};
use slint::{ComponentHandle, Model};

use super::dl_ctl::{DL_REMOVE, DlTarget};
use super::drag_ctl::Add;
use super::{
    DialogCtx, MenuCtx, PagesCtl, local_route, pin_error_text, post_pages, toast, toast_owned,
    vec_model,
};
use crate::bridge::with_shell;
use crate::i18n::{t, tf};
use crate::meta::guarded;
use crate::pages::downloads::ButtonState;
use crate::pages::library::{PIN_META_SCOPE, PinMeta, pin_meta_key};
use crate::pages::share;
use crate::pages::sidebar_artists as artists;
use crate::{AppState, CardItem, MenuEntry, MenuState, Page, Pages, warn};

/// Kart menüsü eylemleri (şarkı eylemleri `MenuAction`, liste seçici 200.., klasör 300..,
/// indirme 400..).
pub(super) const CARD_PIN: i32 = 100;
pub(super) const CARD_RENAME: i32 = 101;
/// Alt menü: klasöre taşı.
pub(super) const CARD_MOVE: i32 = 102;
pub(super) const CARD_DELETE: i32 = 103;
/// Ana sayfa kartı: sanatçıyı ana sayfada gizle ("İlgilenmiyorum").
pub(super) const CARD_HIDE_ARTIST: i32 = 104;
const CARD_PLAY: i32 = 105;
const CARD_SHUFFLE: i32 = 106;
const CARD_NEXT: i32 = 107;
const CARD_QUEUE: i32 = 108;
const CARD_DOWNLOAD: i32 = 109;
const CARD_DL_REMOVE: i32 = 110;
const CARD_DL_RESUME: i32 = 111;
const CARD_NEW_LIST: i32 = 112;
const CARD_NEW_FOLDER: i32 = 113;
/// Alt menü: başka bir çalma listesine ekle.
const CARD_ADD_TO: i32 = 114;
const CARD_GO: i32 = 115;
const CARD_OPEN: i32 = 136;
const CARD_FOLLOW: i32 = 116;
const CARD_BLOCK_ARTIST: i32 = 117;
const CARD_RADIO: i32 = 118;
const CARD_REMOVE_AUTO: i32 = 119;
/// Alt menü: paylaş.
const CARD_SHARE: i32 = 120;
const CARD_COPY_LINK: i32 = 121;
const CARD_OPEN_WEB: i32 = 122;
/// Liste araçları (`list_tools_ctl.rs`): yerel liste menüsünde.
const CARD_DUPLICATES: i32 = 123;
const CARD_HISTORY: i32 = 124;
const CARD_SET_OP: i32 = 125;
const CARD_FROM_HISTORY: i32 = 126;
/// Yerel liste: "Bu liste zevkimi etkilemesin" aç / kapat.
const CARD_TASTE_OFF: i32 = 127;
/// Klasör kartı: içinde alt klasör oluştur.
const CARD_SUBFOLDER: i32 = 128;
/// Yerel liste / beğenilenler: "Arkadaşa gönder" (`.flowy-share`, ayar açıkken).
const CARD_SHARE_FILE: i32 = 129;
/// Android: bağlantıyı sistem paylaşım sayfasıyla paylaş (`ACTION_SEND`).
#[cfg(target_os = "android")]
const CARD_SHARE_SHEET: i32 = 135;
/// Yerel liste / beğenilenler: liste kartı (görsel).
const CARD_SHARE_CARD: i32 = 137;
const CARD_REFRESH: i32 = 138;
const CARD_SAVE_COPY: i32 = 139;
const CARD_WEEK_BASE: i32 = 140;
const CARD_EXPORT: i32 = 144;
const CARD_AUTO_DOWNLOAD: i32 = 130;
/// Alt menü girişleri: liste ekleme (999_998 yeni, 1_000_000 + dizin), klasör (1_999_997
/// klasör dışı, 1_999_998 yeni, 2_000_000 + dizin).
const CARD_LIST_NEW: i32 = 999_998;
const CARD_LIST_BASE: i32 = 1_000_000;
const CARD_FOLDER_NONE: i32 = 1_999_997;
const CARD_FOLDER_NEW: i32 = 1_999_998;
const CARD_FOLDER_BASE: i32 = 2_000_000;
/// Eylem aralığı genişliği (aralıklar çakışmasın diye sabit); pratikte sınırsız: hiçbir liste
/// sessizce kesilmez.
const SUB_MAX: usize = 900_000;
/// Alt menüde aynı anda çizilen en çok giriş; fazlası "aramayla bul" satırıyla bildirilir ve
/// arama tüm girişlerde çalışır.
const SUB_VIEW_MAX: usize = 150;
/// Alt menüde bu kadardan çok giriş varsa üstünde arama kutusu açılır.
pub(super) const SUB_SEARCH_MIN: usize = 15;

/// Kart menüsünün alt menü verisi ve bağlantısı (eylem anında gerekir).
#[derive(Clone, Default)]
pub(super) struct CardSubs {
    weeks: Vec<i64>,
    pub lists: Vec<(i64, String)>,
    pub folders: Vec<(i64, String)>,
    pub link: Option<String>,
    /// Liste şu an zevk profilini etkilemiyor.
    pub taste_off: bool,
}

impl CardSubs {
    fn from_facts(f: &CardFacts) -> Self {
        Self {
            weeks: f.weeks.iter().map(|(_, period)| *period).collect(),
            lists: f.lists.clone(),
            folders: f.folders.clone(),
            link: f.link.clone(),
            taste_off: f.taste_off,
        }
    }

    fn week_route(&self, action: i32) -> Option<crate::pages::automatic::Route> {
        let period = self.weeks.get((action - CARD_WEEK_BASE) as usize)?;
        Some(crate::pages::automatic::Route {
            id: flowy_core::ListId::WeeklyDiscovery,
            period: Some(*period),
        })
    }
}

/// İndirme girişinin durumu.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) enum DlFact {
    /// İndirilecek bir şey yok (boş liste, sanatçı): giriş gösterilmez.
    #[default]
    Hidden,
    Idle,
    /// İniyor: yüzde.
    Active(i32),
    Done,
    Paused,
    Failed,
}

/// Menüyü kurmak için gereken olgular.
#[derive(Clone, Debug, Default)]
pub(super) struct CardFacts {
    pub detail_export: bool,
    pub automatic_current: bool,
    pub automatic_refresh: bool,
    pub weeks: Vec<(String, i64)>,
    pub auto_download: bool,
    /// "local" | "liked" | "album" | "artist" | başka (ana sayfa kartı).
    pub kind: String,
    pub pinned: bool,
    /// Yerel liste ya da beğenilenler boş.
    pub empty: bool,
    pub dl: DlFact,
    /// Başka çalma listeleri ("Başka bir çalma listesine ekle").
    pub lists: Vec<(i64, String)>,
    pub folders: Vec<(i64, String)>,
    pub in_folder: bool,
    /// Klasör kartı: klasörün düzeyi (en üst düzey 1); alt klasör için en çok
    /// `flowy_store::MAX_FOLDER_DEPTH`.
    pub folder_depth: usize,
    /// Yerel liste bir YouTube listesinden geldi: "Sil" yerine "Kitaplıktan kaldır".
    pub yt_linked: bool,
    /// Paylaşılabilir bağlantı (yoksa Paylaş gösterilmez).
    pub link: Option<String>,
    pub followed: bool,
    /// Sanatçı engelli ("Bu sanatçıyı çalma" açık).
    pub blocked: bool,
    /// Kenar çubuğundaki otomatik sanatçı satırı.
    pub auto: bool,
    /// Ana sayfa kartı: "İlgilenmiyorum".
    pub home_hide: bool,
    /// Yerel liste "Bu liste zevkimi etkilemesin" modunda.
    pub taste_off: bool,
    /// "Arkadaşa gönder" gösterilir (ayar açık, liste boş değil).
    pub share_file: bool,
    /// Kartın açılabileceği bir sayfa var ("Aç" girişi).
    pub openable: bool,
    /// Menü kartın kendi sayfasının başlığından açıldı.
    pub here: bool,
}

pub(super) struct MenuModel {
    pub entries: Vec<MenuEntry>,
    /// Her ana girişin alt menüsü (alt menüsü olmayanda boş).
    pub subs: Vec<Vec<MenuEntry>>,
}

fn it(label: &str, action: i32, icon: &str, group: i32) -> MenuEntry {
    MenuEntry {
        label: label.into(),
        action,
        enabled: true,
        icon: icon.into(),
        group,
        ..Default::default()
    }
}

trait EntryExt {
    fn key(self, k: &str) -> Self;
    fn danger(self) -> Self;
    fn active(self) -> Self;
    fn off(self) -> Self;
}

impl EntryExt for MenuEntry {
    fn key(mut self, k: &str) -> Self {
        self.shortcut = k.into();
        self
    }
    fn danger(mut self) -> Self {
        self.danger = true;
        self
    }
    fn active(mut self) -> Self {
        self.active = true;
        self
    }
    fn off(mut self) -> Self {
        self.enabled = false;
        self
    }
}

#[derive(Default)]
struct Builder {
    entries: Vec<MenuEntry>,
    subs: Vec<Vec<MenuEntry>>,
}

impl Builder {
    fn push(&mut self, e: MenuEntry) {
        self.entries.push(e);
        self.subs.push(Vec::new());
    }

    /// Alt menülü giriş (`▸`); alt menü boşsa hiç eklenmez.
    fn push_sub(&mut self, mut e: MenuEntry, sub: Vec<MenuEntry>) {
        if sub.is_empty() {
            return;
        }
        e.submenu = true;
        self.entries.push(e);
        self.subs.push(sub);
    }

    fn finish(self) -> MenuModel {
        MenuModel {
            entries: self.entries,
            subs: self.subs,
        }
    }
}

fn dl_entry(d: &DlFact, group: i32) -> Option<MenuEntry> {
    Some(match d {
        DlFact::Hidden => return None,
        DlFact::Idle => it(t("İndir"), CARD_DOWNLOAD, "download", group),
        DlFact::Active(pct) => it(
            &tf("İndiriliyor… %{pct}", &[("pct", &pct)]),
            CARD_DOWNLOAD,
            "download",
            group,
        )
        .active()
        .off(),
        DlFact::Done => it(
            t("İndirildi: kaldır"),
            CARD_DL_REMOVE,
            "circle-check-fill",
            group,
        )
        .active(),
        DlFact::Paused => it(t("İndirmeyi sürdür"), CARD_DL_RESUME, "download", group),
        DlFact::Failed => it(
            t("İndirmeyi yeniden dene"),
            CARD_DL_RESUME,
            "download",
            group,
        ),
    })
}

fn add_to_sub(f: &CardFacts) -> Vec<MenuEntry> {
    let mut v = vec![it(t("Yeni çalma listesi…"), CARD_LIST_NEW, "plus", 0)];
    v.extend(
        f.lists
            .iter()
            .take(SUB_MAX)
            .enumerate()
            .map(|(i, (_, n))| it(n, CARD_LIST_BASE + i as i32, "list-music", 1)),
    );
    v
}

fn move_sub(f: &CardFacts) -> Vec<MenuEntry> {
    let mut v = Vec::new();
    if f.in_folder {
        v.push(it(t("Klasör dışına"), CARD_FOLDER_NONE, "library-big", 0));
    }
    v.extend(
        f.folders
            .iter()
            .take(SUB_MAX)
            .enumerate()
            .map(|(i, (_, n))| it(n, CARD_FOLDER_BASE + i as i32, "folder", 1)),
    );
    v.push(it(t("Yeni klasör…"), CARD_FOLDER_NEW, "folder-plus", 2));
    v
}

fn share_sub(f: &CardFacts) -> Vec<MenuEntry> {
    let mut v = Vec::new();
    if f.link.is_some() {
        #[cfg(target_os = "android")]
        v.push(it(t("Paylaş"), CARD_SHARE_SHEET, "share-2", 0));
        v.push(it(t("Bağlantıyı kopyala"), CARD_COPY_LINK, "link", 0));
        v.push(it(
            t("YouTube Music'te aç"),
            CARD_OPEN_WEB,
            "external-link",
            0,
        ));
    }
    if f.kind == "local" && !f.empty {
        v.push(it(t("Kart olarak paylaş"), CARD_SHARE_CARD, "share-2", 1));
    }
    if f.share_file {
        v.push(it(t("Arkadaşa gönder"), CARD_SHARE_FILE, "share-2", 1));
    }
    v
}

fn pin_entry(pinned: bool, label_on: &str, label_off: &str, group: i32) -> MenuEntry {
    if pinned {
        it(label_off, CARD_PIN, "pin-fill", group).active()
    } else {
        it(label_on, CARD_PIN, "pin", group)
    }
}

/// Oynat, Karıştır, Sıradakine ekle, Sıraya ekle.
fn play_group(b: &mut Builder, group: i32) {
    b.push(it(t("Oynat"), CARD_PLAY, "play", group));
    b.push(it(t("Karıştır"), CARD_SHUFFLE, "shuffle", group));
    b.push(it(t("Sıradakine ekle"), CARD_NEXT, "skip-forward", group));
    b.push(it(t("Sıraya ekle"), CARD_QUEUE, "list-plus", group).key("Q"));
}

/// "Otomatik indir" anahtarı (yerel liste: listeye sonradan eklenenler de iner; beğenilenler:
/// kota içinde otomatik indirme kaynağı). Açıkken işaretli görünür.
fn auto_download_entry(f: &CardFacts, group: i32) -> MenuEntry {
    let entry = it(
        t("Otomatik indir"),
        CARD_AUTO_DOWNLOAD,
        if f.auto_download {
            "circle-check-fill"
        } else {
            "download"
        },
        group,
    );
    if f.auto_download {
        entry.active()
    } else {
        entry
    }
}

/// Kart ve kenar çubuğu satırı menüsü. Hiçbir giriş ölü değildir: eylemi olmayan gösterilmez.
pub(super) fn card_menu_model(f: &CardFacts) -> MenuModel {
    let mut b = Builder::default();
    match f.kind.as_str() {
        "local" => {
            if !f.empty {
                play_group(&mut b, 0);
            }
            b.push(it(t("Yeniden adlandır"), CARD_RENAME, "pencil", 1));
            if let Some(d) = dl_entry(&f.dl, 1) {
                b.push(d);
            }
            if !f.empty {
                b.push(auto_download_entry(f, 1));
            }
            let delete = if f.yt_linked {
                t("Kitaplıktan kaldır")
            } else {
                t("Sil")
            };
            b.push(it(delete, CARD_DELETE, "trash-2", 1).key("Del").danger());
            b.push(it(t("Çalma listesi oluştur"), CARD_NEW_LIST, "plus", 2));
            b.push(it(t("Yeni klasör"), CARD_NEW_FOLDER, "folder-plus", 2));
            b.push(it(
                t("Geçmişten liste oluştur"),
                CARD_FROM_HISTORY,
                "clock-3",
                2,
            ));
            b.push_sub(it(t("Klasöre taşı"), CARD_MOVE, "folder", 3), move_sub(f));
            if !f.empty {
                b.push_sub(
                    it(
                        t("Başka bir çalma listesine ekle"),
                        CARD_ADD_TO,
                        "list-plus",
                        3,
                    )
                    .key("P"),
                    add_to_sub(f),
                );
            }
            // Liste araçları: yalnız istenince açılır.
            if !f.empty {
                b.push(it(t("Tekrarları bul"), CARD_DUPLICATES, "search", 4));
            }
            b.push(it(t("Liste geçmişi"), CARD_HISTORY, "history", 4));
            if !f.empty {
                b.push(it(t("Listelerle işlem"), CARD_SET_OP, "library-big", 4));
            }
            b.push(pin_entry(
                f.pinned,
                t("Sabitle"),
                t("Sabitlemeyi kaldır"),
                5,
            ));
            // Dinlemeler geçmişe ve istatistiğe yazılır, zevk profiline ve önerilere yazılmaz.
            let taste = if f.taste_off {
                it(
                    t("Bu liste zevkimi etkilemesin"),
                    CARD_TASTE_OFF,
                    "circle-check-fill",
                    5,
                )
                .active()
            } else {
                it(t("Bu liste zevkimi etkilemesin"), CARD_TASTE_OFF, "ban", 5)
            };
            b.push(taste);
            b.push_sub(
                it(t("Paylaş"), CARD_SHARE, "share-2", 6).key("S"),
                share_sub(f),
            );
        }
        "folder" => {
            if f.folder_depth > 0 && f.folder_depth < flowy_store::MAX_FOLDER_DEPTH {
                b.push(it(
                    t("Alt klasör oluştur"),
                    CARD_SUBFOLDER,
                    "folder-plus",
                    0,
                ));
            }
        }
        "liked" => {
            if !f.empty {
                play_group(&mut b, 0);
            }
            if let Some(d) = dl_entry(&f.dl, 1) {
                b.push(d);
            }
            if !f.empty {
                b.push(auto_download_entry(f, 1));
                b.push(it(t("Kart olarak paylaş"), CARD_SHARE_CARD, "share-2", 1));
            }
            if f.share_file {
                b.push(it(t("Arkadaşa gönder"), CARD_SHARE_FILE, "share-2", 1));
            }
            if !f.empty {
                b.push_sub(
                    it(
                        t("Başka bir çalma listesine ekle"),
                        CARD_ADD_TO,
                        "list-plus",
                        2,
                    )
                    .key("P"),
                    add_to_sub(f),
                );
            }
        }
        "album" => {
            play_group(&mut b, 0);
            if !f.here {
                b.push(it(t("Albüme git"), CARD_GO, "disc-album", 1));
            }
            if let Some(d) = dl_entry(&f.dl, 1) {
                b.push(d);
            }
            b.push_sub(
                it(
                    t("Başka bir çalma listesine ekle"),
                    CARD_ADD_TO,
                    "list-plus",
                    2,
                )
                .key("P"),
                add_to_sub(f),
            );
            b.push(pin_entry(
                f.pinned,
                t("Sabitle"),
                t("Sabitlemeyi kaldır"),
                3,
            ));
            b.push_sub(
                it(t("Paylaş"), CARD_SHARE, "share-2", 4).key("S"),
                share_sub(f),
            );
        }
        "artist" => {
            b.push(
                if f.followed {
                    it(t("Takibi bırak"), CARD_FOLLOW, "circle-check-fill", 0).active()
                } else if f.blocked {
                    // Engelli sanatçı takip edilmez: önce engel kalkmalı.
                    it(t("Takip et (engelli)"), CARD_FOLLOW, "user-plus", 0).off()
                } else {
                    it(t("Takip et"), CARD_FOLLOW, "user-plus", 0)
                }
                .key("F"),
            );
            let block = if f.blocked {
                t("Bu sanatçıyı yeniden çal")
            } else {
                t("Bu sanatçıyı çalma")
            };
            b.push(it(block, CARD_BLOCK_ARTIST, "ban", 0));
            b.push(it(t("Sanatçı sayfasına git"), CARD_GO, "user-round", 1));
            b.push(pin_entry(
                f.pinned,
                t("Sanatçıyı sabitle"),
                t("Sabitlemeyi kaldır"),
                1,
            ));
            // Engelli sanatçının radyosu onun şarkısıyla başlardı: giriş gösterilmez.
            if !f.blocked {
                b.push(it(t("Sanatçı radyosuna git"), CARD_RADIO, "radio", 1).key("R"));
            }
            if f.auto {
                b.push(it(t("Kitaplıktan kaldır"), CARD_REMOVE_AUTO, "x", 2));
            }
            b.push_sub(
                it(t("Paylaş"), CARD_SHARE, "share-2", 3).key("S"),
                share_sub(f),
            );
        }
        "playlist" => {
            play_group(&mut b, 0);
            if let Some(d) = dl_entry(&f.dl, 1) {
                b.push(d);
            }
            b.push_sub(
                it(
                    t("Başka bir çalma listesine ekle"),
                    CARD_ADD_TO,
                    "list-plus",
                    2,
                )
                .key("P"),
                add_to_sub(f),
            );
        }
        "automatic" => {
            if !f.empty {
                play_group(&mut b, 0);
                b.push(it(t("Listelerime kaydet"), CARD_SAVE_COPY, "list-plus", 1));
                if let Some(d) = dl_entry(&f.dl, 1) {
                    b.push(d);
                }
            }
            if f.automatic_current {
                let refresh = it(t("Yenile"), CARD_REFRESH, "refresh-cw", 1);
                b.push(if f.automatic_refresh {
                    refresh
                } else {
                    refresh.off()
                });
                b.push(pin_entry(
                    f.pinned,
                    t("Sabitle"),
                    t("Sabitlemeyi kaldır"),
                    1,
                ));
            }
            for (i, (label, _)) in f.weeks.iter().enumerate() {
                b.push(it(label, CARD_WEEK_BASE + i as i32, "history", 2));
            }
        }
        "smart" => {
            play_group(&mut b, 0);
            b.push(it(t("Çalma listesine dönüştür"), CARD_LIST_NEW, "plus", 1));
        }
        "lanlist" | "lanlikes" => {
            play_group(&mut b, 0);
        }
        _ => {}
    }
    if f.detail_export
        && matches!(
            f.kind.as_str(),
            "local" | "liked" | "playlist" | "smart" | "automatic"
        )
    {
        b.push(it(
            t("Çalma listesini dışa aktar"),
            CARD_EXPORT,
            "download",
            7,
        ));
    }
    // Hiçbir kart ölü menü açmaz: sayfası olan her kartta "Aç" vardır.
    if f.openable && !matches!(f.kind.as_str(), "local" | "liked" | "album" | "artist") {
        b.push(it(t("Aç"), CARD_OPEN, "external-link", 8));
    }
    if f.home_hide && f.kind != "artist" {
        b.push(it(t("İlgilenmiyorum"), CARD_HIDE_ARTIST, "x", 9));
    }
    b.finish()
}

/// Tuş (`e.text`) giriş kısayoluyla eşleşiyor mu ("Q": büyük küçük fark etmez, "Del").
pub(super) fn shortcut_matches(shortcut: &str, text: &str) -> bool {
    if shortcut.is_empty() || text.is_empty() {
        return false;
    }
    if shortcut == "Del" {
        return text == "\u{7f}";
    }
    shortcut.chars().count() == 1 && shortcut.to_lowercase() == text.to_lowercase()
}

/// Etiketinde `query` geçen girişler (büyük/küçük harf ve Türkçe i/İ farkı gözetmez).
fn filter_entries(entries: &[MenuEntry], query: &str) -> Vec<MenuEntry> {
    let q = fold(query);
    if q.is_empty() {
        return entries.to_vec();
    }
    entries
        .iter()
        .filter(|e| fold(&e.label).contains(&q))
        .cloned()
        .collect()
}

/// Alt menüde görünen girişler: süzülmüş liste, en çok [`SUB_VIEW_MAX`] satır; fazlası için
/// etkin olmayan bir "aramayla bul" satırı eklenir (sessiz kesilme yok).
fn view_entries(all: &[MenuEntry], query: &str) -> Vec<MenuEntry> {
    let mut v = filter_entries(all, query);
    if v.len() > SUB_VIEW_MAX {
        let more = v.len() - SUB_VIEW_MAX;
        v.truncate(SUB_VIEW_MAX);
        v.push(
            it(
                &tf("… {more} giriş daha: aramayla bul", &[("more", &more)]),
                0,
                "",
                9,
            )
            .off(),
        );
    }
    v
}

pub(crate) fn fold(s: &str) -> String {
    s.trim()
        .chars()
        .flat_map(|c| match c {
            'İ' | 'I' | 'ı' => Some('i'),
            c => c.to_lowercase().next(),
        })
        .collect()
}

fn download_fact(state: ButtonState, progress: f32) -> DlFact {
    match state {
        ButtonState::Idle => DlFact::Idle,
        ButtonState::Active => DlFact::Active((progress * 100.0).round() as i32),
        ButtonState::Done => DlFact::Done,
        ButtonState::Paused => DlFact::Paused,
        ButtonState::Failed => DlFact::Failed,
    }
}

/// Store iş parçacığında okunan olgular.
struct Read {
    facts: CardFacts,
    /// İndirme durumu için kartın şarkı anahtarları (yerel liste, beğenilenler).
    keys: Option<Vec<String>>,
}

impl PagesCtl {
    /// Kart / kenar çubuğu satırı menüsü: bilgiler Store'dan okunur, menü hazır olunca açılır.
    pub(super) fn card_menu(&mut self, card: CardItem, x: f32, y: f32, detail_export: bool) {
        let kind = card.kind.to_string();
        if kind == "track"
            && self
                .ui()
                .is_some_and(|ui| ui.global::<crate::Phone>().get_active())
            && let Some(track) = self
                .card_tracks
                .get(card.id.as_str())
                .and_then(|(tracks, i)| tracks.get(*i))
                .cloned()
        {
            let liked = self.is_hearted(&flowy_core::track_key(&track));
            let dl = self.menu_dl_code(&track);
            let (mut entries, subs) = super::menu_entries_with(&track, liked, false, dl, None);
            if self
                .home_card_artists
                .contains_key(&format!("track|{}", card.id))
            {
                entries.push(MenuEntry {
                    label: t("İlgilenmiyorum").into(),
                    action: CARD_HIDE_ARTIST,
                    enabled: true,
                    icon: "x".into(),
                    group: 9,
                    ..Default::default()
                });
            }
            self.open_menu_with_subs(
                super::MenuCtx::Track {
                    track,
                    list: "home-card".into(),
                    index: 0,
                    tags: Vec::new(),
                    row: None,
                    acct: None,
                },
                card.title.to_string(),
                entries,
                subs,
                x,
                y,
            );
            return;
        }

        let (id, title, pinned) = (card.id.to_string(), card.title.to_string(), card.pinned);
        let art = if kind == "automatic" {
            self.automatic_view(&id)
                .map(crate::images::automatic::key)
                .unwrap_or_default()
        } else {
            card.art_url.to_string()
        };
        let home_hide = self.route.0 == Page::Home
            && matches!(kind.as_str(), "track" | "album" | "artist")
            && self.home_card_artists.contains_key(&format!("{kind}|{id}"));
        let auto = kind == "artist" && self.sidebar_auto_artist(&id);
        self.menu_gen += 1;
        let gen_ = self.menu_gen;
        let route_gen = self.route_gen;
        self.store(move |st| {
            let read = read_facts(st, &kind, &id, &title, pinned);
            post_pages(move |p| {
                if p.menu_gen != gen_ {
                    return;
                }
                if detail_export && p.route_gen != route_gen {
                    return;
                }
                let mut f = read.facts;
                f.detail_export = detail_export;
                f.share_file = crate::pages::share_file::export_enabled()
                    && !f.empty
                    && matches!(f.kind.as_str(), "local" | "liked");
                f.home_hide = home_hide;
                let to = crate::pages::card_route(&kind, &id);
                // Telefonda menü sayfanın kendi başlığından da açılır: kendine götüren giriş olmaz.
                f.here = p
                    .ui()
                    .is_some_and(|ui| ui.global::<crate::Phone>().get_active())
                    && to.as_ref() == Some(&p.route);
                f.openable = to.is_some() && !f.here;
                f.auto = auto;
                if kind == "automatic" {
                    let Some(view) = p.automatic_view(&id) else {
                        return;
                    };
                    f.empty = view.content.tracks.is_empty();
                    f.automatic_current = crate::pages::automatic::Route::parse(&id)
                        .is_some_and(|r| r.period.is_none());
                    f.automatic_refresh = p.can_refresh_automatic();
                    if view.id == flowy_core::ListId::WeeklyDiscovery {
                        f.weeks = p
                            .automatic
                            .earlier
                            .iter()
                            .map(|v| {
                                let date = flowy_store::format_local(
                                    v.refreshed_at_ms.unwrap_or_default(),
                                    flowy_store::local_utc_offset_min(),
                                );
                                let label = tf(
                                    "Haftalık Keşif, {date}",
                                    &[(
                                        "date",
                                        &date.split_whitespace().next().unwrap_or_default(),
                                    )],
                                );
                                (label, v.period)
                            })
                            .collect();
                    }
                    let vm = p.dl.tracker.button(
                        view.content
                            .tracks
                            .iter()
                            .map(track_key)
                            .collect::<Vec<_>>()
                            .iter()
                            .map(String::as_str),
                    );
                    f.dl = download_fact(vm.state, vm.progress);
                }
                if let Some(keys) = &read.keys {
                    let vm = p.dl.tracker.button(keys.iter().map(String::as_str));
                    f.dl = if keys.is_empty() {
                        DlFact::Hidden
                    } else {
                        download_fact(vm.state, vm.progress)
                    };
                }
                let model = card_menu_model(&f);
                if model.entries.is_empty() {
                    return;
                }
                let subs = CardSubs::from_facts(&f);
                let item = CardItem {
                    kind: kind.as_str().into(),
                    id: id.as_str().into(),
                    title: title.as_str().into(),
                    art_url: art.as_str().into(),
                    pinned: f.pinned,
                    round: kind == "artist",
                    ..Default::default()
                };
                p.open_menu_with_subs(
                    MenuCtx::Card(item, Box::new(subs)),
                    title,
                    model.entries,
                    model.subs,
                    x,
                    y,
                );
            });
        });
    }

    /// Kenar çubuğunda bu sanatçı otomatik (takipsiz, sabitsiz) satır mı.
    fn sidebar_auto_artist(&self, id: &str) -> bool {
        let Some(ui) = self.ui() else { return false };
        ui.global::<AppState>()
            .get_library()
            .iter()
            .any(|it| it.kind == "artist" && it.id == id && it.auto)
    }

    /// Alt menüyü doldurur (`MenuState.open-sub`).
    pub(super) fn menu_open_sub(&mut self, index: i32) {
        let Some(ui) = self.ui() else { return };
        let m = ui.global::<MenuState>();
        let sub = usize::try_from(index)
            .ok()
            .and_then(|i| self.menu_subs.get(i))
            .filter(|s| !s.is_empty());
        match sub {
            Some(sub) => {
                m.set_typing(false);
                m.set_sub_search(sub.len() > SUB_SEARCH_MIN);
                m.set_sub_entries(vec_model(view_entries(sub, "")));
                m.set_sub_open(index);
            }
            None => m.invoke_close_sub(),
        }
    }

    /// Alt menü arama kutusu: girişler etikette geçen metne göre süzülür (eylem numaraları
    /// değişmez, seçim doğru girişe gider).
    pub(super) fn menu_sub_filter(&mut self, text: &str) {
        let Some(ui) = self.ui() else { return };
        let m = ui.global::<MenuState>();
        let Some(all) = usize::try_from(m.get_sub_open())
            .ok()
            .and_then(|i| self.menu_subs.get(i))
        else {
            return;
        };
        m.set_sub_entries(vec_model(view_entries(all, text)));
    }

    /// Menü açıkken bir tuşa basıldı: kısayolu olan etkin giriş çalışır (alt menülü giriş
    /// açılır). Çalıştıysa `true`.
    pub(super) fn menu_key(&mut self, text: &str) -> bool {
        let Some(ui) = self.ui() else { return false };
        let m = ui.global::<MenuState>();
        if !m.get_open() {
            return false;
        }
        // Açık alt menüdeki giriş önce, sonra ana menü.
        for e in m.get_sub_entries().iter() {
            if e.enabled && shortcut_matches(&e.shortcut, text) {
                self.menu_activate(e.action);
                return true;
            }
        }
        for (i, e) in m.get_entries().iter().enumerate() {
            if e.enabled && shortcut_matches(&e.shortcut, text) {
                if e.submenu {
                    self.menu_open_sub(i as i32);
                    ui.global::<Pages>()
                        .invoke_request_focus("submenu".into(), 0);
                } else {
                    self.menu_activate(e.action);
                }
                return true;
            }
        }
        false
    }

    pub(super) fn shuffle_card(&mut self, card: CardItem) {
        if card.kind == "track" {
            if let Some((tracks, start)) = self.card_tracks.get(card.id.as_str()).cloned() {
                self.send(AppCommand::PlayContext {
                    tracks,
                    start,
                    source: QueueSource::Single,
                });
                self.send(AppCommand::SetShuffle(true));
            }
        } else {
            self.card_action(card, CardSubs::default(), CARD_SHUFFLE, 0., 0.);
        }
    }

    pub(super) fn play_desktop_card(&mut self, card: CardItem) {
        if self.ui().is_some_and(|ui| {
            let pg = ui.global::<Pages>();
            pg.get_playing_card_kind() == card.kind
                && (card.kind == "liked" || pg.get_playing_card_id() == card.id)
        }) {
            self.send(AppCommand::TogglePlay);
            return;
        }
        if card.kind == "track" {
            if let Some((tracks, i)) = self.card_tracks.get(card.id.as_str()).cloned() {
                self.send(AppCommand::PlayContext {
                    tracks,
                    start: i,
                    source: QueueSource::Single,
                });
            }
        } else if card.kind == "playlist" {
            let source = QueueSource::Playlist(card.id.to_string());
            let meta = PinMeta {
                title: card.title.to_string(),
                subtitle: card.subtitle.to_string(),
                art_url: card.art_url.to_string(),
            };
            self.record_played(&source, Some(&meta));
            let ticket = self.begin_play();
            self.resolve_card(
                card,
                Add::Play {
                    shuffle: false,
                    source,
                    ticket,
                },
            );
        } else {
            self.card_action(card, CardSubs::default(), CARD_PLAY, 0., 0.);
        }
    }
    /// Kart menüsünden seçilen eylem.
    pub(super) fn card_action(
        &mut self,
        card: CardItem,
        subs: CardSubs,
        action: i32,
        x: f32,
        y: f32,
    ) {
        let id = card.id.to_string();
        let kind = card.kind.to_string();
        let title = card.title.to_string();
        let local_id: Option<i64> = (kind == "local").then(|| id.parse().ok()).flatten();
        // Oynatma bağlamı ve indirme hedefi (liste / beğenilenler / albüm).
        let source = match (kind.as_str(), local_id) {
            ("local", Some(n)) => Some(QueueSource::Playlist(local_route(n))),
            ("liked", _) => Some(QueueSource::Liked),
            ("album", _) => Some(QueueSource::Album(id.clone())),
            ("automatic", _) => Some(QueueSource::Automatic(id.clone())),
            ("playlist" | "smart" | "lanlist" | "lanlikes", _) => {
                Some(QueueSource::Playlist(id.clone()))
            }
            _ => None,
        };
        let target = match (kind.as_str(), local_id) {
            ("local", Some(n)) => Some((CollectionKind::Playlist, local_route(n))),
            ("liked", _) => Some((CollectionKind::Liked, crate::pages::LIKED_ROUTE.to_string())),
            ("album", _) => Some((CollectionKind::Album, id.clone())),
            ("playlist", _) => Some((CollectionKind::Playlist, id.clone())),
            ("automatic", _) => Some((CollectionKind::Automatic, id.clone())),
            _ => None,
        }
        .map(|(kind, id)| DlTarget { kind, id, title });
        match action {
            CARD_EXPORT => {
                if self
                    .detail_card()
                    .is_some_and(|(k, i)| k == kind && i == id)
                {
                    self.playlist_export_menu(x, y);
                }
            }
            CARD_REFRESH if kind == "automatic" => self.refresh_automatic(&id),
            CARD_SAVE_COPY if kind == "automatic" => self.save_automatic(&id),
            action
                if kind == "automatic"
                    && (CARD_WEEK_BASE..CARD_WEEK_BASE + 4).contains(&action) =>
            {
                if let Some(route) = subs.week_route(action) {
                    self.navigate(Page::Playlist, &route.key());
                }
            }
            CARD_HIDE_ARTIST => self.hide_card_artist(&card),
            CARD_PLAY | CARD_SHUFFLE => {
                if let Some(source) = source {
                    let shuffle = action == CARD_SHUFFLE;
                    // Kenar çubuğunun yakın tarihli sırası için: oynatma bu kartın albümünden
                    // ya da listesinden başlıyor.
                    let meta = PinMeta {
                        title: card.title.to_string(),
                        subtitle: self
                            .release_card_artist(&card)
                            .unwrap_or_else(|| card.subtitle.to_string()),
                        art_url: card.art_url.to_string(),
                    };
                    self.record_played(&source, Some(&meta));
                    let ticket = self.begin_play();
                    self.resolve_card(
                        card,
                        Add::Play {
                            shuffle,
                            source,
                            ticket,
                        },
                    );
                }
            }
            CARD_OPEN => {
                if let Some((page, route)) = crate::pages::card_route(&kind, &id) {
                    self.navigate(page, &route);
                }
            }
            CARD_NEXT => self.resolve_card(card, Add::Player),
            CARD_QUEUE => self.resolve_card(card, Add::Queue),
            CARD_DOWNLOAD => {
                if let Some(target) = target {
                    self.resolve_card(card, Add::Download(target));
                }
            }
            CARD_DL_REMOVE => {
                if let Some(target) = target {
                    self.resolve_card(card, Add::DlRemove(target));
                }
            }
            CARD_DL_RESUME => self.resolve_card(card, Add::DlResume),
            CARD_AUTO_DOWNLOAD => {
                let handle = self.handle.clone();
                self.store(move |st| {
                    let result = if let Some(n) = local_id {
                        st.set_playlist_auto_download(n, !st.playlist_auto_download(n))
                    } else if kind == "liked" {
                        // One switch for "new liked songs are downloaded": the automatic
                        // liked source and the follow-up of a downloaded Liked collection go
                        // on and off together, so the switch shows what really happens.
                        let enabled = !liked_auto_download(st);
                        st.set(flowy_store::AUTO_LIKED_KEY, &enabled)
                            .and_then(|_| {
                                st.set_download_collection_auto(
                                    CollectionKind::Liked,
                                    crate::pages::LIKED_ROUTE,
                                    enabled,
                                )
                            })
                            .and_then(|_| {
                                if enabled {
                                    st.auto_download_reset_skips(flowy_store::AutoSource::Liked)
                                } else {
                                    Ok(())
                                }
                            })
                    } else {
                        return;
                    };
                    if result.is_ok() {
                        if let Some(h) = handle {
                            h.send(AppCommand::ReconcileAutoDownloads);
                        }
                        // The settings page shows the liked switch too.
                        post_pages(|p| p.load_auto_download_settings());
                    }
                });
            }
            CARD_NEW_LIST => self.new_playlist_dialog(Vec::new()),
            CARD_DUPLICATES => {
                if let Some(n) = local_id {
                    self.open_duplicates_dialog(n);
                }
            }
            CARD_HISTORY => {
                if let Some(n) = local_id {
                    self.open_history_dialog(n);
                }
            }
            CARD_SET_OP => {
                if let Some(n) = local_id {
                    self.open_set_dialog(n, card.title.to_string());
                }
            }
            CARD_FROM_HISTORY => self.open_history_range_dialog(),
            CARD_NEW_FOLDER => self.open_dialog(
                DialogCtx::NewFolder,
                t("Yeni klasör"),
                "",
                true,
                "",
                t("Oluştur"),
                false,
            ),
            CARD_LIST_NEW => self.resolve_card(card, Add::NewList),
            a if (CARD_LIST_BASE..CARD_LIST_BASE + SUB_MAX as i32).contains(&a) => {
                if let Some((pid, name)) = subs.lists.get((a - CARD_LIST_BASE) as usize).cloned() {
                    self.resolve_card(card, Add::Playlist(pid, name, None));
                }
            }
            CARD_FOLDER_NEW => {
                if let Some(n) = local_id {
                    self.open_dialog(
                        DialogCtx::NewFolderFor(n),
                        t("Yeni klasör"),
                        "",
                        true,
                        "",
                        t("Oluştur ve taşı"),
                        false,
                    );
                }
            }
            CARD_SUBFOLDER => {
                if let Ok(parent) = card.id.parse::<i64>() {
                    self.open_dialog(
                        DialogCtx::NewSubfolder(parent),
                        t("Yeni alt klasör"),
                        "",
                        true,
                        "",
                        t("Oluştur"),
                        false,
                    );
                }
            }
            CARD_FOLDER_NONE => self.move_to_folder(local_id, None),
            a if (CARD_FOLDER_BASE..CARD_FOLDER_BASE + SUB_MAX as i32).contains(&a) => {
                if let Some((fid, _)) = subs.folders.get((a - CARD_FOLDER_BASE) as usize) {
                    self.move_to_folder(local_id, Some(*fid));
                }
            }
            CARD_TASTE_OFF => {
                if let Some(n) = local_id {
                    self.set_taste_off(n, !subs.taste_off);
                }
            }
            CARD_PIN => self.card_pin(&card),
            CARD_RENAME => {
                if let Some(n) = local_id {
                    self.open_dialog(
                        DialogCtx::Rename(n),
                        t("Listeyi yeniden adlandır"),
                        "",
                        true,
                        &card.title,
                        t("Kaydet"),
                        false,
                    );
                }
            }
            CARD_DELETE => {
                if let Some(n) = local_id {
                    let body = tf(
                        "“{name}” kalıcı olarak silinecek.",
                        &[("name", &crate::pages::safe_text(&card.title, 60))],
                    );
                    self.open_dialog(
                        DialogCtx::Delete(n),
                        t("Liste silinsin mi?"),
                        &body,
                        false,
                        "",
                        t("Sil"),
                        true,
                    );
                }
            }
            CARD_GO => match kind.as_str() {
                "album" => self.navigate(Page::Album, &id),
                "artist" => self.navigate(Page::Artist, &id),
                _ => {}
            },
            CARD_FOLLOW => self.toggle_follow(&card),
            CARD_BLOCK_ARTIST => self.toggle_block(&card),
            CARD_RADIO => self.artist_radio(id),
            CARD_REMOVE_AUTO => self.remove_auto_artist(&card),
            CARD_SHARE_CARD => {
                let title = card.title.to_string();
                match (card.kind.as_str(), local_id) {
                    ("local", Some(n)) => {
                        self.share_list(title, subs.link, move |st| st.playlist_tracks(n));
                    }
                    ("liked", _) => self.share_list(title, None, |st| st.liked()),
                    _ => {}
                }
            }
            CARD_SHARE_FILE => {
                let kind = flowy_import::share_file::ShareKind::Playlist;
                let title = card.title.to_string();
                match (card.kind.as_str(), local_id) {
                    ("local", Some(n)) => self.store(move |st| {
                        let res = st.playlist_tracks(n);
                        post_pages(move |p| p.share_file_loaded(kind, title, res));
                    }),
                    ("liked", _) => self.store(move |st| {
                        let res = st.liked();
                        post_pages(move |p| p.share_file_loaded(kind, title, res));
                    }),
                    _ => {}
                }
            }
            CARD_COPY_LINK => match subs.link {
                Some(url) if share::copy_text(&url) => toast(t("Bağlantı kopyalandı")),
                _ => toast(t("Bağlantı kopyalanamadı")),
            },
            #[cfg(target_os = "android")]
            CARD_SHARE_SHEET => match subs.link {
                // `share_link` Kotlin'in arayüz iş parçacığını (en çok 3 sn) bekler: Slint
                // iş parçacığında değil, arka planda çalışır; sonuç bildirimi geri postalanır.
                Some(url) => {
                    std::thread::spawn(move || match share::share_link(&url) {
                        share::Shared::Copied => post_pages(|_| toast(t("Bağlantı kopyalandı"))),
                        share::Shared::Sheet => {}
                        share::Shared::Failed => {
                            post_pages(|_| toast(t("Bağlantı kopyalanamadı")));
                        }
                    });
                }
                None => toast(t("Bağlantı kopyalanamadı")),
            },
            CARD_OPEN_WEB => {
                if let Some(url) = subs.link {
                    // ShellExecute kısa sürer ama arayüz iş parçacığını tutmasın.
                    std::thread::spawn(move || {
                        if !share::open_url(&url) {
                            post_pages(|_| toast(t("Tarayıcı açılamadı")));
                        }
                    });
                }
            }
            _ => {}
        }
    }

    /// Liste ya da beğenilenler okundu: paylaşım dosyası akışına geçer.
    fn share_file_loaded(
        &mut self,
        kind: flowy_import::share_file::ShareKind,
        title: String,
        tracks: anyhow::Result<Vec<Track>>,
    ) {
        match tracks {
            Ok(tracks) => self.share_file_export(kind, title, tracks),
            Err(e) => {
                warn(format!("liste okunamadı: {e:#}"));
                toast(t("Liste okunamadı"));
            }
        }
    }

    /// "Arkadaşa gönder": dosyayı kurar (ağ yok), yerel kaydet penceresini açar ve seçilen
    /// yola hazırlanmış geçici dosyayla yazar (üzerine yazma onayı pencerede sorulur).
    /// YouTube Music dışındaki şarkılar bugün yoktur; olursa eşleştirilmeden dosyaya
    /// girmez ve sayılır (eşleştirme, ağa gideceği için ayrıca onay ister).
    pub(super) fn share_file_export(
        &mut self,
        kind: flowy_import::share_file::ShareKind,
        title: String,
        tracks: Vec<Track>,
    ) {
        use crate::pages::share_file as sf;
        if !sf::export_enabled() {
            return;
        }
        // Dönüştürme ve boyut sınırı arayüz iş parçacığı dışında yapılır.
        let spawned = std::thread::Builder::new()
            .name("flowy-share-prepare".into())
            .spawn(move || {
                let (bytes, text) = match sf::prepare(kind, &title, &tracks) {
                    Ok(v) => v,
                    Err(msg) => return toast_owned(msg),
                };
                crate::transfer::select_file(
                    true,
                    flowy_import::share_file::EXTENSION,
                    sf::SUGGESTED_NAME,
                    move |picked| match picked {
                        Ok(Some(path)) => match crate::transfer::save(&path, &bytes) {
                            Ok(()) => toast_owned(text),
                            Err(e) => {
                                warn(format!("paylaşım dosyası yazılamadı: {e:#}"));
                                toast_owned(t("Paylaşım dosyası kaydedilemedi.").to_string());
                            }
                        },
                        Ok(None) => {}
                        Err(e) => {
                            warn(format!("kaydet penceresi açılamadı: {e:#}"));
                            toast_owned(t("Dosya seçici açılamadı.").to_string());
                        }
                    },
                );
            });
        if spawned.is_err() {
            toast(t("Dosya seçici açılamadı."));
        }
    }

    fn move_to_folder(&mut self, playlist: Option<i64>, folder: Option<i64>) {
        let Some(playlist) = playlist else { return };
        self.store(move |st| match st.move_playlist(playlist, folder) {
            Ok(()) => post_pages(|p| p.reload_library_and_sidebar()),
            Err(e) => {
                warn(format!("liste taşınamadı: {e:#}"));
                toast(t("Liste taşınamadı"));
            }
        });
    }

    /// Sabitle / sabitlemeyi kaldır. Albüm ve sanatçı sabitlenirken adı ve görseli kenar
    /// çubuğu için önbelleğe yazılır.
    fn card_pin(&mut self, card: &CardItem) {
        let id = card.id.to_string();
        let kind = match card.kind.as_str() {
            "local" => PinKind::Playlist,
            "automatic" => PinKind::Automatic,
            "album" => PinKind::Album,
            "artist" => PinKind::Artist,
            _ => return,
        };
        let want = !card.pinned;
        let title = card.title.to_string();
        let art = card.art_url.to_string();
        self.store(move |st| match st.set_pinned(kind, &id, want) {
            Ok(()) => {
                if want && matches!(kind, PinKind::Album | PinKind::Artist | PinKind::Automatic) {
                    let art_url = if art.is_empty() && kind == PinKind::Artist {
                        artists::visits(st)
                            .into_iter()
                            .find(|v| v.id == id)
                            .map(|v| v.art_url)
                            .unwrap_or_default()
                    } else {
                        art
                    };
                    let meta = PinMeta {
                        title,
                        subtitle: String::new(),
                        art_url,
                    };
                    if let Ok(j) = serde_json::to_string(&meta) {
                        // ~100 yıl: önbellek temizlenene kadar kalır.
                        let _ = st.cache_put_scoped(
                            PIN_META_SCOPE,
                            &pin_meta_key(kind, &id),
                            &j,
                            3_153_600_000,
                        );
                    }
                }
                post_pages(move |p| {
                    p.reload_library_and_sidebar();
                    // Aynı öğenin sayfası açıksa başlıktaki raptiye de güncellenir.
                    let shown = p
                        .detail_pin
                        .as_ref()
                        .is_some_and(|(k, key, _)| *k == kind && *key == id);
                    if shown && let Some(ui) = p.ui() {
                        ui.global::<crate::DetailState>().set_pinned(want);
                    }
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
        });
    }

    fn toggle_follow(&mut self, card: &CardItem) {
        let (id, name) = (card.id.to_string(), card.title.to_string());
        self.store(move |st| {
            let was = artists::is_followed(st, &id);
            if !was && blocked_key(st, &id, &name).is_some() {
                // Engelli sanatçı kenar çubuğunda görünmez: takibi sessizce yutma.
                let who = crate::pages::safe_text(&name, 60);
                post_pages(move |_| {
                    toast_owned(tf(
                        "“{who}” engelli: takip için önce “Bu sanatçıyı yeniden çal” deyin",
                        &[("who", &who)],
                    ));
                });
                return;
            }
            let res = if was {
                artists::unfollow(st, &id)
            } else {
                artists::follow(st, &id, &name, "")
            };
            match res {
                Ok(()) => post_pages(move |p| {
                    p.reload_library_and_sidebar();
                    let who = crate::pages::safe_text(&name, 60);
                    toast_owned(if was {
                        tf("“{who}” takipten çıkarıldı", &[("who", &who)])
                    } else {
                        tf(
                            "“{who}” takip ediliyor, kenar çubuğunda görünür",
                            &[("who", &who)],
                        )
                    });
                }),
                Err(e) => {
                    warn(format!("takip değiştirilemedi: {e:#}"));
                    toast(t("İşlem tamamlanamadı"));
                }
            }
        });
    }

    /// "Bu sanatçıyı çalma": ana sayfa, akıllı karıştırma ve radyo onu bir daha getirmez.
    /// Açıkken aynı giriş engeli kaldırır.
    fn toggle_block(&mut self, card: &CardItem) {
        let (id, name) = (card.id.to_string(), card.title.to_string());
        self.store(move |st| {
            // Kayıt kimlikle ya da yalnız adla tutulmuş olabilir: bulunan anahtar açılır.
            if let Some(key) = blocked_key(st, &id, &name) {
                post_pages(move |p| {
                    p.unhide_artist(key);
                    toast_owned(tf(
                        "“{name}” yeniden çalınacak",
                        &[("name", &crate::pages::safe_text(&name, 60))],
                    ));
                });
                return;
            }
            match st.hide_artist(Some(&id), &name) {
                Ok(Some(row)) => {
                    // Engellenen sanatçı takipte ve sabitte kalmaz (kenar çubuğunda çelişki
                    // olmasın).
                    let _ = artists::unfollow(st, &id);
                    let _ = st.set_pinned(PinKind::Artist, &id, false);
                    post_pages(move |p| {
                        // Kuyrukta sırada bekleyen şarkıları da düşer (çalan şarkı kalır).
                        p.send_quiet(AppCommand::DropHiddenArtistTracks);
                        let text = tf(
                            "“{name}” artık çalınmayacak",
                            &[("name", &crate::pages::safe_text(&row.name, 60))],
                        );
                        p.artist_hidden_with(row, &text);
                        p.reload_library_and_sidebar();
                    });
                }
                Ok(None) => {}
                Err(e) => {
                    warn(format!("sanatçı engellenemedi: {e:#}"));
                    toast(t("Sanatçı engellenemedi"));
                }
            }
        });
    }

    /// Otomatik sanatçıyı kenar çubuğundan kalıcı kaldırır; "Geri al" ile döner.
    fn remove_auto_artist(&mut self, card: &CardItem) {
        let (id, name) = (card.id.to_string(), card.title.to_string());
        self.store(move |st| match artists::remove_auto(st, &id) {
            Ok(()) => post_pages(move |p| {
                p.reload_library_and_sidebar();
                let text = tf(
                    "“{name}” kenar çubuğundan kaldırıldı",
                    &[("name", &crate::pages::safe_text(&name, 60))],
                );
                with_shell(|sh| {
                    sh.show_undo_toast(&text, move || {
                        post_pages(move |p| {
                            p.store(move |st| {
                                if let Err(e) = artists::restore_auto(st, &id) {
                                    warn(format!("sanatçı geri alınamadı: {e:#}"));
                                    toast(t("Geri alınamadı"));
                                }
                                post_pages(|p| p.reload_library_and_sidebar());
                            });
                        });
                    })
                });
            }),
            Err(e) => {
                warn(format!("sanatçı kaldırılamadı: {e:#}"));
                toast(t("İşlem tamamlanamadı"));
            }
        });
    }

    /// Sanatçı radyosu: sayfa açık olmasa da sanatçının ilk şarkısından başlatılır.
    pub(super) fn sinema_radyo(&mut self, id: &str, name: &str) {
        if id.is_empty() {
            return;
        }
        let (id, name) = (id.to_owned(), name.to_owned());
        self.store(move |st| {
            if !is_blocked(st, &id, &name) {
                post_pages(move |p| p.artist_radio(id));
            }
        });
    }

    fn artist_radio(&mut self, id: String) {
        let Some(meta) = self.meta.clone() else {
            toast(t("Müzik servisine bağlanılamadı"));
            return;
        };
        toast(t("Sanatçı radyosu hazırlanıyor"));
        meta.clone().spawn(async move {
            let yt = meta.yt.clone();
            let res = guarded(async move { yt.artist(&id).await }).await;
            post_pages(move |p| match res {
                Ok(a) => match a.top_tracks.into_iter().next() {
                    Some(t) => p.send(AppCommand::StartRadio(t)),
                    None => toast(t("Sanatçı radyosu başlatılamadı")),
                },
                Err(e) => {
                    warn(format!("sanatçı radyosu başlatılamadı: {e}"));
                    toast(t("Sanatçı radyosu başlatılamadı"));
                }
            });
        });
    }

    /// İndirme sürdürme: duraklatılmış ya da başarısız şarkıları yeniden başlatır.
    pub(super) fn resume_downloads_of(&mut self, tracks: &[Track]) {
        for t in tracks {
            if matches!(
                self.dl.tracker.state(&track_key(t)),
                Some(DownloadState::Paused | DownloadState::Failed)
            ) {
                self.send_quiet(AppCommand::ResumeDownloads(Some(t.clone())));
            }
        }
    }

    /// İndirilenlerden kaldırma (başlıktaki menüyle aynı yol).
    pub(super) fn remove_download_of(&mut self, target: DlTarget, tracks: Vec<Track>) {
        self.dl_menu_action(target, tracks, DL_REMOVE);
    }
}

/// Sanatçıyı engelleyen kayıt anahtarı (kimlik ya da ad anahtarıyla); engelli değilse `None`.
fn blocked_key(st: &flowy_store::Store, id: &str, name: &str) -> Option<String> {
    [
        hidden_artist_key(Some(id), name),
        hidden_artist_key(None, name),
    ]
    .into_iter()
    .flatten()
    .find(|k| st.hidden_artist(k).ok().flatten().is_some())
}

/// Sanatçı engelli mi.
fn is_blocked(st: &flowy_store::Store, id: &str, name: &str) -> bool {
    blocked_key(st, id, name).is_some()
}

/// Store iş parçacığında: kartın türüne göre menünün olguları.
fn read_facts(st: &flowy_store::Store, kind: &str, id: &str, name: &str, hint: bool) -> Read {
    let pins = st.pinned().unwrap_or_default();
    let is_pinned = |k: PinKind, key: &str| pins.iter().any(|(pk, pkey)| *pk == k && pkey == key);
    let mut f = CardFacts {
        kind: kind.to_string(),
        pinned: hint,
        ..Default::default()
    };
    let mut keys = None;
    let lists = |skip: Option<i64>| -> Vec<(i64, String)> {
        st.playlists_sorted(flowy_store::LibrarySort::Recent)
            .unwrap_or_default()
            .into_iter()
            .filter(|p| Some(p.id) != skip)
            .map(|p| (p.id, p.name))
            .collect()
    };
    match kind {
        "automatic" => f.pinned = is_pinned(PinKind::Automatic, id),
        "local" => {
            if let Ok(n) = id.parse::<i64>() {
                f.pinned = is_pinned(PinKind::Playlist, id);
                f.taste_off = st.playlist_taste_off(n);
                f.auto_download = st.playlist_auto_download(n);
                let tracks = st.playlist_tracks(n).unwrap_or_default();
                f.empty = tracks.is_empty();
                keys = Some(tracks.iter().map(track_key).collect());
                f.lists = lists(Some(n));
                // İç içe klasörler yolla gösterilir ("Üst › Alt"): taşıma listesinde ayırt edilir.
                let all = st.folders().unwrap_or_default();
                f.folders = all
                    .iter()
                    .map(|fo| {
                        (
                            fo.id,
                            crate::pages::library::folder_title(&all, fo.id)
                                .unwrap_or_else(|| fo.name.clone()),
                        )
                    })
                    .collect();
                f.in_folder = st
                    .playlists()
                    .unwrap_or_default()
                    .iter()
                    .any(|p| p.id == n && p.folder.is_some());
                if let Ok(Some(yt)) = st.yt_id_of_playlist(n) {
                    f.link = share::playlist_url(&yt);
                    f.yt_linked = true;
                }
            }
        }
        "folder" => {
            if let Ok(n) = id.parse::<i64>() {
                f.folder_depth = flowy_store::folder_depth(&st.folders().unwrap_or_default(), n);
            }
        }
        "liked" => {
            f.auto_download = liked_auto_download(st);
            // Android'de birleşik liste; indirme durumu yalnız indirilebilir şarkılardan.
            let tracks = crate::pages::library::liked_for_ui(st).unwrap_or_default();
            f.empty = tracks.is_empty();
            keys = Some(
                super::dl_ctl::dl_scope_for_liked(&tracks)
                    .iter()
                    .map(track_key)
                    .collect(),
            );
            f.lists = lists(None);
        }
        "album" => {
            f.pinned = is_pinned(PinKind::Album, id);
            f.link = share::album_url(id);
            (f.dl, keys) = remote_dl(st, CollectionKind::Album, id);
            f.lists = lists(None);
        }
        "playlist" => {
            (f.dl, keys) = remote_dl(st, CollectionKind::Playlist, id);
            f.lists = lists(None);
        }
        "artist" => {
            f.pinned = is_pinned(PinKind::Artist, id);
            f.link = share::artist_url(id);
            f.followed = artists::is_followed(st, id);
            f.blocked = is_blocked(st, id, name);
        }
        _ => {}
    }
    Read { facts: f, keys }
}

/// Uzak (albüm / hesap listesi) kartın indirme durumu: kayıt yoksa "İndir". Kayıt varsa
/// "İndirildi" yalnız üyelerin gerçek indirme durumundan gelir (`keys` arayüzde indirme
/// takipçisiyle okunur): kuyrukta, duraklatılmış ya da hatalı koleksiyon "İndirildi" sayılmaz.
fn remote_dl(
    st: &flowy_store::Store,
    kind: CollectionKind,
    id: &str,
) -> (DlFact, Option<Vec<String>>) {
    match st.download_collection_members(kind, id) {
        None => (DlFact::Idle, None),
        // Üyesi olmayan kayıt: indirilecek bir şey yok.
        Some(members) if members.is_empty() => (DlFact::Done, None),
        Some(members) => (
            DlFact::Idle,
            Some(
                members
                    .into_iter()
                    .map(|(p, t)| format!("{p}:{t}"))
                    .collect(),
            ),
        ),
    }
}

/// Whether new liked songs are downloaded: by the automatic liked source, or because the
/// downloaded Liked collection follows its list (the card menu's "Otomatik indir" switch
/// shows and changes both).
fn liked_auto_download(st: &flowy_store::Store) -> bool {
    st.get::<bool>(flowy_store::AUTO_LIKED_KEY).unwrap_or(false)
        || st.download_collection_auto(CollectionKind::Liked, crate::pages::LIKED_ROUTE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_liked_switch_shows_either_way_new_liked_songs_are_downloaded() {
        // N14: the automatic liked source and the Liked collection's follow-up are one switch.
        let st = flowy_store::Store::open_in_memory().unwrap();
        assert!(!liked_auto_download(&st));
        st.download_collection_add(CollectionKind::Liked, crate::pages::LIKED_ROUTE, "B", &[])
            .unwrap();
        assert!(
            liked_auto_download(&st),
            "the downloaded Liked list follows"
        );
        st.set_download_collection_auto(CollectionKind::Liked, crate::pages::LIKED_ROUTE, false)
            .unwrap();
        assert!(!liked_auto_download(&st));
        st.set(flowy_store::AUTO_LIKED_KEY, &true).unwrap();
        assert!(liked_auto_download(&st));
    }

    fn base(kind: &str) -> CardFacts {
        CardFacts {
            kind: kind.into(),
            lists: vec![(2, "Yol".into()), (3, "Spor".into())],
            folders: vec![(1, "Arşiv".into())],
            ..Default::default()
        }
    }

    fn labels(m: &MenuModel) -> Vec<String> {
        m.entries.iter().map(|e| e.label.to_string()).collect()
    }

    fn sub_labels(m: &MenuModel, action: i32) -> Vec<String> {
        let i = m.entries.iter().position(|e| e.action == action).unwrap();
        m.subs[i].iter().map(|e| e.label.to_string()).collect()
    }

    /// Her menüde: alt menü yalnız `submenu` girişinde, eylemler benzersiz, gruplar sıralı.
    fn assert_consistent(m: &MenuModel) {
        assert_eq!(m.entries.len(), m.subs.len());
        let mut seen = std::collections::HashSet::new();
        for (e, sub) in m.entries.iter().zip(&m.subs) {
            assert!(!e.label.is_empty());
            assert_eq!(e.submenu, !sub.is_empty(), "{}", e.label);
            assert!(seen.insert(e.action), "çift eylem: {}", e.label);
            for s in sub {
                assert!(!s.submenu, "iç içe alt menü yok: {}", s.label);
                assert!(seen.insert(s.action), "çift eylem: {}", s.label);
            }
        }
        let g: Vec<i32> = m.entries.iter().map(|e| e.group).collect();
        assert!(g.windows(2).all(|w| w[0] <= w[1]), "gruplar sıralı: {g:?}");
    }

    #[test]
    fn local_playlist_menu_has_every_real_action_in_reference_order() {
        let m = card_menu_model(&CardFacts {
            dl: DlFact::Idle,
            ..base("local")
        });
        assert_consistent(&m);
        assert_eq!(
            labels(&m),
            [
                "Oynat",
                "Karıştır",
                "Sıradakine ekle",
                "Sıraya ekle",
                "Yeniden adlandır",
                "İndir",
                "Otomatik indir",
                "Sil",
                "Çalma listesi oluştur",
                "Yeni klasör",
                "Geçmişten liste oluştur",
                "Klasöre taşı",
                "Başka bir çalma listesine ekle",
                "Tekrarları bul",
                "Liste geçmişi",
                "Listelerle işlem",
                "Sabitle",
                "Bu liste zevkimi etkilemesin",
                "Paylaş",
            ]
        );
        let shortcuts: Vec<(String, String)> = m
            .entries
            .iter()
            .filter(|e| !e.shortcut.is_empty())
            .map(|e| (e.label.to_string(), e.shortcut.to_string()))
            .collect();
        assert_eq!(
            shortcuts,
            [
                ("Sıraya ekle".to_string(), "Q".to_string()),
                ("Sil".to_string(), "Del".to_string()),
                (
                    "Başka bir çalma listesine ekle".to_string(),
                    "P".to_string()
                ),
                ("Paylaş".to_string(), "S".to_string()),
            ]
        );
        assert_eq!(sub_labels(&m, CARD_MOVE), ["Arşiv", "Yeni klasör…"]);
        assert_eq!(
            sub_labels(&m, CARD_ADD_TO),
            ["Yeni çalma listesi…", "Yol", "Spor"]
        );
        // Paylaşılacak bağlantı yok: yalnız liste kartı kalır; sil kırmızı. Boş listenin kartı
        // da yoktur, Paylaş hiç gösterilmez.
        assert_eq!(sub_labels(&m, CARD_SHARE), ["Kart olarak paylaş"]);
        let empty = card_menu_model(&CardFacts {
            empty: true,
            ..base("local")
        });
        assert!(!labels(&empty).contains(&"Paylaş".to_string()));
        assert!(
            m.entries
                .iter()
                .find(|e| e.action == CARD_DELETE)
                .unwrap()
                .danger
        );
    }

    #[test]
    fn local_menu_states_pinned_empty_folder_and_youtube_origin() {
        let mut f = base("local");
        f.pinned = true;
        f.empty = true;
        f.in_folder = true;
        f.yt_linked = true;
        f.link = Some("https://music.youtube.com/playlist?list=PL1".into());
        let m = card_menu_model(&f);
        assert_consistent(&m);
        let l = labels(&m);
        // Boş listede çalma, kuyruk, indirme ve "başka listeye ekle" yok.
        for gone in [
            "Oynat",
            "Karıştır",
            "Sıraya ekle",
            "İndir",
            "Başka bir çalma listesine ekle",
        ] {
            assert!(!l.contains(&gone.to_string()), "{gone}");
        }
        assert!(l.contains(&"Kitaplıktan kaldır".to_string()));
        // Boş listede tekrar ve liste işlemi anlamsız; geçmiş (geri yükleme) kalır.
        for gone in ["Tekrarları bul", "Listelerle işlem"] {
            assert!(!l.contains(&gone.to_string()), "{gone}");
        }
        assert!(l.contains(&"Liste geçmişi".to_string()));
        let pin = m.entries.iter().find(|e| e.action == CARD_PIN).unwrap();
        assert_eq!(pin.label.as_str(), "Sabitlemeyi kaldır");
        assert_eq!(pin.icon.as_str(), "pin-fill");
        assert!(pin.active);
        assert_eq!(
            sub_labels(&m, CARD_MOVE),
            ["Klasör dışına", "Arşiv", "Yeni klasör…"]
        );
        assert_eq!(
            sub_labels(&m, CARD_SHARE),
            ["Bağlantıyı kopyala", "YouTube Music'te aç"]
        );
    }

    #[test]
    fn share_for_a_friend_is_hidden_until_the_setting_is_on() {
        for kind in ["local", "liked"] {
            let off = card_menu_model(&base(kind));
            assert!(
                !labels(&off).contains(&"Arkadaşa gönder".to_string())
                    && !off
                        .subs
                        .iter()
                        .flatten()
                        .any(|e| e.action == CARD_SHARE_FILE),
                "{kind}"
            );
        }
        // Açıkken yerel listede "Paylaş" altında, beğenilenlerde doğrudan görünür.
        let on = card_menu_model(&CardFacts {
            share_file: true,
            ..base("local")
        });
        assert_consistent(&on);
        assert_eq!(
            sub_labels(&on, CARD_SHARE),
            ["Kart olarak paylaş", "Arkadaşa gönder"]
        );
        let liked = card_menu_model(&CardFacts {
            share_file: true,
            ..base("liked")
        });
        assert_consistent(&liked);
        assert!(
            liked
                .entries
                .iter()
                .any(|e| e.action == CARD_SHARE_FILE && e.label.as_str() == "Arkadaşa gönder")
        );
        // Bağlantılı listede hepsi birlikte durur.
        let both = card_menu_model(&CardFacts {
            share_file: true,
            link: Some("https://music.youtube.com/playlist?list=PLx".into()),
            ..base("local")
        });
        assert_eq!(
            sub_labels(&both, CARD_SHARE),
            [
                "Bağlantıyı kopyala",
                "YouTube Music'te aç",
                "Kart olarak paylaş",
                "Arkadaşa gönder"
            ]
        );
    }

    #[test]
    fn list_tools_are_local_playlist_entries_with_their_own_actions() {
        let m = card_menu_model(&base("local"));
        assert_consistent(&m);
        for (label, action) in [
            ("Tekrarları bul", CARD_DUPLICATES),
            ("Liste geçmişi", CARD_HISTORY),
            ("Listelerle işlem", CARD_SET_OP),
            ("Geçmişten liste oluştur", CARD_FROM_HISTORY),
        ] {
            let e = m.entries.iter().find(|e| e.label.as_str() == label);
            assert_eq!(e.map(|e| e.action), Some(action), "{label}");
        }
        // Beğenilenler, albüm ve sanatçı menülerinde liste araçları yok.
        for kind in ["liked", "album", "artist"] {
            let l = labels(&card_menu_model(&base(kind)));
            for tool in [
                "Tekrarları bul",
                "Liste geçmişi",
                "Listelerle işlem",
                "Geçmişten liste oluştur",
            ] {
                assert!(!l.contains(&tool.to_string()), "{kind}: {tool}");
            }
        }
    }

    #[test]
    fn download_entry_follows_the_collection_state() {
        let entry = |d: DlFact| {
            card_menu_model(&CardFacts {
                dl: d,
                ..base("liked")
            })
            .entries
            .into_iter()
            .find(|e| {
                e.action != CARD_AUTO_DOWNLOAD
                    && (e.icon.contains("download") || e.icon.contains("circle"))
            })
        };
        assert_eq!(entry(DlFact::Idle).unwrap().label.as_str(), "İndir");
        let a = entry(DlFact::Active(42)).unwrap();
        assert_eq!(a.label.as_str(), "İndiriliyor… %42");
        assert!(!a.enabled, "ilerleme satırı basılamaz");
        let d = entry(DlFact::Done).unwrap();
        assert_eq!(d.action, CARD_DL_REMOVE);
        assert!(d.active);
        assert_eq!(entry(DlFact::Paused).unwrap().action, CARD_DL_RESUME);
        assert_eq!(
            entry(DlFact::Failed).unwrap().label.as_str(),
            "İndirmeyi yeniden dene"
        );
        assert!(entry(DlFact::Hidden).is_none());
    }

    #[test]
    fn auto_download_switch_sits_with_the_download_entry_below_play() {
        for kind in ["local", "liked"] {
            let m = card_menu_model(&CardFacts {
                dl: DlFact::Idle,
                auto_download: true,
                ..base(kind)
            });
            assert_consistent(&m);
            let l = labels(&m);
            assert_eq!(l[0], "Oynat", "{kind}: the primary action stays first");
            let i = l.iter().position(|x| x == "Otomatik indir").unwrap();
            assert!(m.entries[i].active, "{kind}: switched on shows as marked");
            assert_eq!(m.entries[i].group, m.entries[i - 1].group, "{kind}");
            // Off: same place, not marked. An empty list has nothing to download.
            let off = card_menu_model(&CardFacts {
                dl: DlFact::Idle,
                ..base(kind)
            });
            assert!(
                off.entries
                    .iter()
                    .all(|e| e.label.as_str() != "Otomatik indir" || !e.active)
            );
            let empty = card_menu_model(&CardFacts {
                empty: true,
                ..base(kind)
            });
            assert!(empty.entries.iter().all(|e| e.action != CARD_AUTO_DOWNLOAD));
        }
    }

    #[test]
    fn liked_menu_has_no_pin_rename_delete_or_folder_actions() {
        let m = card_menu_model(&CardFacts {
            dl: DlFact::Idle,
            ..base("liked")
        });
        assert_consistent(&m);
        assert_eq!(
            labels(&m),
            [
                "Oynat",
                "Karıştır",
                "Sıradakine ekle",
                "Sıraya ekle",
                "İndir",
                "Otomatik indir",
                "Kart olarak paylaş",
                "Başka bir çalma listesine ekle"
            ]
        );
        for e in &m.entries {
            assert!(!matches!(
                e.action,
                CARD_PIN | CARD_RENAME | CARD_DELETE | CARD_MOVE
            ));
        }
        // Boş beğenilenlerde gösterilecek bir şey kalmaz: menü açılmaz.
        let empty = card_menu_model(&CardFacts {
            empty: true,
            ..base("liked")
        });
        assert!(empty.entries.is_empty());
    }

    #[test]
    fn classic_detail_export_is_available_only_for_exportable_lists() {
        for kind in [
            "local",
            "liked",
            "playlist",
            "smart",
            "automatic",
            "album",
            "locallib",
            "lanlist",
            "lanlikes",
        ] {
            let mut facts = base(kind);
            let has_export = |f: &CardFacts| {
                card_menu_model(f)
                    .entries
                    .iter()
                    .any(|e| e.action == CARD_EXPORT)
            };
            assert!(!has_export(&facts));
            facts.detail_export = true;
            assert_eq!(
                has_export(&facts),
                matches!(kind, "local" | "liked" | "playlist" | "smart" | "automatic")
            );
        }
    }

    #[test]
    fn open_week_menu_keeps_the_period_shown_before_a_refresh() {
        let mut facts = base("automatic");
        facts.weeks = vec![("1".into(), 10), ("2".into(), 9)];
        let model = card_menu_model(&facts);
        let action = model
            .entries
            .iter()
            .find(|e| e.label == "2")
            .unwrap()
            .action;
        let subs = CardSubs::from_facts(&facts);
        facts.weeks.insert(0, ("0".into(), 11));
        assert_eq!(subs.week_route(action).unwrap().period, Some(9));
        assert_eq!(facts.weeks[1].1, 10);
    }

    #[test]
    fn automatic_menu_has_its_own_actions_and_archives() {
        let mut facts = base("automatic");
        facts.dl = DlFact::Idle;
        facts.automatic_current = true;
        facts.automatic_refresh = true;
        facts.weeks = vec![("1".into(), 10), ("2".into(), 9)];
        let model = card_menu_model(&facts);
        let actions: Vec<_> = model.entries.iter().map(|e| e.action).collect();
        for action in [
            CARD_REFRESH,
            CARD_SAVE_COPY,
            CARD_PIN,
            CARD_DOWNLOAD,
            CARD_WEEK_BASE,
            CARD_WEEK_BASE + 1,
        ] {
            assert!(actions.contains(&action));
        }
        assert!(!actions.contains(&CARD_DELETE));
        facts.automatic_current = false;
        let archive = card_menu_model(&facts);
        assert!(
            !archive
                .entries
                .iter()
                .any(|e| matches!(e.action, CARD_PIN | CARD_REFRESH))
        );
    }

    #[test]
    fn playlist_smart_and_lan_cards_never_get_an_empty_menu() {
        for kind in ["playlist", "smart", "lanlist", "lanlikes"] {
            let m = card_menu_model(&CardFacts {
                openable: true,
                ..base(kind)
            });
            assert_consistent(&m);
            let l = labels(&m);
            assert!(l.contains(&"Oynat".to_string()), "{kind}: {l:?}");
            assert!(l.contains(&"Karıştır".to_string()), "{kind}: {l:?}");
            assert!(l.contains(&"Aç".to_string()), "{kind}: {l:?}");
        }
        // Başka açılabilir kart (ör. bilgisayar kartı): en az "Aç".
        let host = card_menu_model(&CardFacts {
            openable: true,
            ..base("lanhost")
        });
        assert_eq!(labels(&host), ["Aç"]);
        // Akıllı listede sabitleme ve indirme yoktur (ölü giriş olmaz).
        let smart = card_menu_model(&CardFacts {
            openable: true,
            ..base("smart")
        });
        assert!(smart.entries.iter().all(|e| e.action != CARD_PIN));
    }

    #[test]
    fn album_menu_offers_page_download_pin_and_share() {
        let mut f = base("album");
        f.link = Some("https://music.youtube.com/browse/MPREb_1".into());
        f.dl = DlFact::Done;
        let m = card_menu_model(&f);
        assert_consistent(&m);
        let l = labels(&m);
        for want in ["Albüme git", "İndirildi: kaldır", "Sabitle", "Paylaş"] {
            assert!(l.contains(&want.to_string()), "{want}");
        }
    }

    #[test]
    fn a_menu_opened_from_the_page_itself_has_no_entry_leading_back_to_it() {
        let go = t("Albüme git").to_string();
        let mut f = base("album");
        assert!(labels(&card_menu_model(&f)).contains(&go));
        f.here = true;
        let m = card_menu_model(&f);
        assert!(!labels(&m).contains(&go));
        assert_consistent(&m);
    }

    #[test]
    fn artist_menu_follows_the_reference_structure() {
        let mut f = base("artist");
        f.link = Some("https://music.youtube.com/channel/UC1".into());
        let m = card_menu_model(&f);
        assert_consistent(&m);
        assert_eq!(
            labels(&m),
            [
                "Takip et",
                "Bu sanatçıyı çalma",
                "Sanatçı sayfasına git",
                "Sanatçıyı sabitle",
                "Sanatçı radyosuna git",
                "Paylaş"
            ]
        );
        let key = |label: &str| {
            m.entries
                .iter()
                .find(|e| e.label.as_str() == label)
                .map(|e| e.shortcut.to_string())
                .unwrap()
        };
        assert_eq!(key("Takip et"), "F");
        assert_eq!(key("Sanatçı radyosuna git"), "R");
        assert_eq!(key("Paylaş"), "S");
        // Takipte, engelli, sabitli, otomatik satır.
        f.followed = true;
        f.blocked = true;
        f.pinned = true;
        f.auto = true;
        let m = card_menu_model(&f);
        assert_consistent(&m);
        let l = labels(&m);
        for want in [
            "Takibi bırak",
            "Bu sanatçıyı yeniden çal",
            "Sabitlemeyi kaldır",
            "Kitaplıktan kaldır",
        ] {
            assert!(l.contains(&want.to_string()), "{want}");
        }
        let follow = m.entries.iter().find(|e| e.action == CARD_FOLLOW).unwrap();
        assert!(follow.active);
        assert_eq!(follow.icon.as_str(), "circle-check-fill");
        // Bağlantısı olmayan sanatçıda Paylaş yok.
        f.link = None;
        assert!(!labels(&card_menu_model(&f)).contains(&"Paylaş".to_string()));
    }

    #[test]
    fn home_cards_keep_only_the_not_interested_entry() {
        let m = card_menu_model(&CardFacts {
            kind: "track".into(),
            home_hide: true,
            ..Default::default()
        });
        assert_eq!(labels(&m), ["İlgilenmiyorum"]);
        // Başka sayfadaki şarkı kartında menü yok.
        assert!(
            card_menu_model(&CardFacts {
                kind: "track".into(),
                ..Default::default()
            })
            .entries
            .is_empty()
        );
        // Albüm kartında ana sayfa girişi menünün sonuna eklenir.
        let mut f = base("album");
        f.home_hide = true;
        let m = card_menu_model(&f);
        assert_eq!(m.entries.last().unwrap().action, CARD_HIDE_ARTIST);
        assert_consistent(&m);
    }

    #[test]
    fn shortcuts_match_keys_case_insensitively_and_delete() {
        assert!(shortcut_matches("Q", "q"));
        assert!(shortcut_matches("Q", "Q"));
        assert!(!shortcut_matches("Q", "w"));
        assert!(!shortcut_matches("", "q"));
        assert!(shortcut_matches("Del", "\u{7f}"));
        assert!(!shortcut_matches("Del", "d"));
        assert!(!shortcut_matches("Q", ""));
    }

    #[test]
    fn blocked_artist_has_no_radio_entry() {
        let mut f = base("artist");
        f.blocked = true;
        let m = card_menu_model(&f);
        assert_consistent(&m);
        assert!(m.entries.iter().all(|e| e.action != CARD_RADIO));
        assert!(labels(&m).contains(&"Bu sanatçıyı yeniden çal".to_string()));
    }

    #[test]
    fn sub_menu_filter_ignores_case_and_turkish_dotted_i() {
        let entries: Vec<MenuEntry> = ["Işık", "ilk Liste", "Yol", "İkinci"]
            .iter()
            .enumerate()
            .map(|(i, n)| it(n, CARD_LIST_BASE + i as i32, "list-music", 1))
            .collect();
        let got = |q: &str| -> Vec<i32> {
            filter_entries(&entries, q)
                .iter()
                .map(|e| e.action - CARD_LIST_BASE)
                .collect()
        };
        assert_eq!(got(""), [0, 1, 2, 3]);
        assert_eq!(got("  "), [0, 1, 2, 3]);
        assert_eq!(got("YOL"), [2]);
        // i / İ / ı / I tek harf sayılır.
        assert_eq!(got("ik"), [0, 3]);
        assert!(got("yok").is_empty());
        // Süzülen girişler eylem numarasını korur: seçim doğru listeye gider.
        assert_eq!(
            filter_entries(&entries, "yol")[0].action,
            CARD_LIST_BASE + 2
        );
    }

    #[test]
    fn action_ranges_do_not_overlap() {
        let sub = SUB_MAX as i32;
        let ranges = [
            (CARD_LIST_BASE, CARD_LIST_BASE + sub),
            (CARD_FOLDER_BASE, CARD_FOLDER_BASE + sub),
        ];
        let single = [CARD_LIST_NEW, CARD_FOLDER_NONE, CARD_FOLDER_NEW];
        for (a, b) in ranges {
            for s in single {
                assert!(!(a..b).contains(&s), "{s} aralıkta: {a}..{b}");
            }
        }
        assert!(ranges[0].1 <= ranges[1].0 || ranges[1].1 <= ranges[0].0);
        // Uzun liste kesilmez ve arama eşiğini aşar.
        let f = CardFacts {
            kind: "liked".into(),
            lists: (0..600).map(|i| (i, format!("L{i}"))).collect(),
            ..Default::default()
        };
        assert_eq!(add_to_sub(&f).len(), 601);
        assert!(add_to_sub(&f).len() > SUB_SEARCH_MIN);
    }

    #[test]
    fn long_sub_menu_shows_a_hint_and_search_covers_every_entry() {
        let f = CardFacts {
            kind: "liked".into(),
            lists: (0..2500).map(|i| (i, format!("L{i}"))).collect(),
            ..Default::default()
        };
        let all = add_to_sub(&f);
        assert_eq!(all.len(), 2501);
        let shown = view_entries(&all, "");
        assert_eq!(shown.len(), SUB_VIEW_MAX + 1);
        let hint = shown.last().unwrap();
        assert!(!hint.enabled && hint.label.contains("aramayla bul"));
        // 2400. listeye yalnız aramayla ulaşılır; eylem numarası değişmez.
        let found = view_entries(&all, "L2400");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].action, CARD_LIST_BASE + 2400);
    }

    /// Menünün sunduğu her eylem `card_action` içinde bir işleyiciye bağlı: modeldeki her
    /// `CARD_*` sabiti, alt menü açan üst girişler (arayüz açar) dışında, `card_action`
    /// gövdesinde de geçer. Ölü giriş eklenirse bu test kırılır.
    #[test]
    fn every_menu_action_is_wired_to_a_handler() {
        let src = include_str!("menu_ctl.rs");
        let model_src = section(
            src,
            "pub(super) fn card_menu_model",
            "pub(super) fn shortcut_matches",
        );
        let sub_src = section(src, "fn dl_entry", "/// Kart ve kenar çubuğu satırı menüsü");
        let handler = section(src, "pub(super) fn card_action", "fn move_to_folder");
        // Alt menü açan üst girişler arayüzde açılır (`menu_open_sub`), eylem çalışmaz.
        let openers = ["CARD_MOVE", "CARD_ADD_TO", "CARD_SHARE"];
        let mut seen = std::collections::BTreeSet::new();
        for text in [model_src, sub_src] {
            for name in consts_in(text) {
                if !openers.contains(&name.as_str()) {
                    seen.insert(name);
                }
            }
        }
        assert!(seen.len() >= 20, "beklenenden az eylem: {seen:?}");
        for name in &seen {
            assert!(handler.contains(name.as_str()), "{name} için işleyici yok");
        }
        // Seçici dizin aralıkları da işleyicide.
        for base in ["CARD_LIST_BASE", "CARD_FOLDER_BASE"] {
            assert!(handler.contains(base), "{base}");
        }
    }

    fn section<'a>(src: &'a str, from: &str, to: &str) -> &'a str {
        let a = src.find(from).expect(from);
        let b = a + src[a..].find(to).expect(to);
        &src[a..b]
    }

    fn consts_in(text: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut rest = text;
        while let Some(i) = rest.find("CARD_") {
            let tail = &rest[i..];
            let end = tail
                .find(|c: char| !(c.is_ascii_uppercase() || c == '_' || c.is_ascii_digit()))
                .unwrap_or(tail.len());
            out.push(tail[..end].to_string());
            rest = &tail[end..];
        }
        out
    }
}
