//! Sanatçı sayfası: diskografinin yüklenmesi ve sayfalanması, "En son çıkan", beğenilen
//! parçalar, diskografi görünümü (pencereli satırlar, yayın şarkılarının tembel yüklenmesi) ve
//! geri dönünce kalınan yer. Saf kurallar `pages/discography.rs` içindedir.

use std::ops::Range;

use tokio::task::AbortHandle;

use super::*;
use crate::meta::guarded_abortable;
use crate::pages::discography::{
    BlockMetrics, ReleaseFilter, ReleaseSort, SAVED_TTL_SECS, SavedArtist, TrackBook, TrackQueue,
    anchor_y, arrange, artist_key, block_tops, grid_tops, grid_window, liked_by, newest,
    placeholder_rows, releases_key, window,
};
use crate::pages::{release_card, release_line};
use crate::{DiscoState, ReleaseItem};
use flowy_plugin_api::{AlbumSummary, Artist, ReleasePage};

/// Diskografideki yayın şarkılarının düz listesi ve sanatçının beğenilen parçaları.
pub(super) const RELEASE_LIST: &str = "disco";
pub(super) const LIKED_LIST: &str = "artistliked";

/// Sanatçı sayfasındaki diskografi önizlemesinde en çok kart.
const PREVIEW_MAX: usize = 14;
/// Görünür alanın üstünde ve altında kurulu tutulan pay.
const OVERSCAN: f32 = 600.0;
/// Listenin sonuna bu kadar kala sonraki sayfa istenir.
const NEAR_END: f32 = 2400.0;
/// Kaç sanatçının yeri ve diskografisi oturum boyunca hatırlanır.
const REMEMBERED: usize = 12;

/// Sayfanın geri dönünce kurulan hali.
#[derive(Debug, Clone, Default)]
struct Place {
    main_y: f32,
    disco: Return,
    liked_y: f32,
    expanded: bool,
    preview: i32,
    filter: i32,
    sort: i32,
    query: SharedString,
}

/// Listede ekranın üstündeki yayın ve onun içinde ne kadar inildiği. Liste yeniden kurulurken
/// (şarkılar daha gelmemiş, yükseklikler başka) aynı yayına dönülür.
#[derive(Debug, Clone, PartialEq)]
struct Spot {
    id: String,
    down: f32,
}

/// Geri dönüşte yeri konacak kaydırma: liste daha gelmemiş olabilir.
#[derive(Debug, Clone, Default)]
struct Return {
    y: f32,
    at: Option<Spot>,
}

/// Şarkıları gelince yapılacak iş (düğmeye basıldığında daha yüklenmemişti).
#[derive(Debug, Clone, Copy)]
enum Pending {
    Save(f32, f32),
    Download(f32, f32),
}

/// Listenin dizilmiş hali. Dizinleri yalnız kurulduğu `disc` için geçerlidir; ikisi birlikte
/// değişir (`ArtistCtl::set_disc`).
#[derive(Default)]
struct Layout {
    order: Vec<usize>,
    tops: Vec<f32>,
    range: Range<usize>,
    items: Option<Rc<VecModel<ReleaseItem>>>,
}

/// Değişmeden önceki liste: görünen yayın yeni dizilişte de yerinde kalsın.
struct Before {
    releases: Vec<AlbumSummary>,
    layout: Layout,
}

#[derive(Default)]
pub(super) struct ArtistCtl {
    id: String,
    name: String,
    view: ArtistView,
    disc: Discography,
    /// Bu oturumda ağdan alındı (kayıttan ya da raflardan değil).
    fresh: bool,
    /// Sanatçı sayfası (raflar) geldi mi; gelmeden "diskografi yok" denemez.
    shown: bool,
    /// Rafların en az biri dolu (10+): devamı var demektir.
    shelf_full: bool,
    page_loading: bool,
    page_failed: bool,
    /// Yeni sanatçıda ve sayfadan çıkınca artar: eski sayfa yanıtları sayılmaz.
    seq: u64,
    page_task: Option<AbortHandle>,
    /// Ekrandaki sayfa kaydedilmiş bilgiden (alındığı an, sn).
    saved_at: Option<i64>,
    // Diskografi görünümü
    layout: Layout,
    y: f32,
    h: f32,
    /// Geri dönüldü ama liste kalınan yeri daha göstermiyor. Kaydırınca, sıra değişince ya da
    /// başka sayfa gelmeyecekse düşer.
    returning: Option<Return>,
    queue: TrackQueue,
    track_tasks: Vec<AbortHandle>,
    book: TrackBook,
    models: HashMap<String, ModelRc<TrackRow>>,
    pending: Option<(String, Pending)>,
    places: VecDeque<(String, Place)>,
    sessions: VecDeque<(String, Discography)>,
}

impl ArtistCtl {
    /// Yayın listesini değiştirmenin tek yolu: eski listenin dizilişi yenisine kalmaz.
    fn set_disc(&mut self, disc: Discography) -> Before {
        Before {
            releases: std::mem::replace(&mut self.disc, disc).releases,
            layout: std::mem::take(&mut self.layout),
        }
    }

    /// Piksel ve yayın aynı konumdan alınır.
    fn position(layout: &Layout, releases: &[AlbumSummary], y: f32) -> Return {
        let Layout { order, tops, .. } = layout;
        let at = tops[..order.len()]
            .partition_point(|&t| t <= y)
            .checked_sub(1)
            .map(|i| Spot {
                id: releases[order[i]].id.clone(),
                down: y - tops[i],
            });
        Return { y, at }
    }

    /// Pencere 80 px'de bir güncellenir, kaydırma her değişimde Slint'e yazılır.
    fn observe_visible(&mut self, d: &DiscoState) {
        if d.get_restored_seq() == d.get_restore_seq() {
            let h = d.get_disco_h();
            self.observe(d.get_disco_y(), if h > 0.0 { h } else { self.h });
        }
    }

    /// Büyüyen pencerenin alt sınırda yaptığı kırpma, kullanıcı kaydırması sayılmaz.
    fn observe(&mut self, y: f32, h: f32) {
        let y = y.max(0.0);
        let clipped = h > self.h && y < self.y && self.y - y <= h - self.h + 1.0;
        if !clipped && (y - self.y).abs() > 1.0 {
            self.returning = None;
        }
        self.y = y;
        self.h = h;
    }

    /// Dönülecek yer şimdiki dizilişte nerede; `true`: yerine konabildi.
    fn return_to(&self, back: &Return, order: &[usize], tops: &[f32]) -> (f32, bool) {
        let found = back.at.as_ref().and_then(|s| {
            let i = order
                .iter()
                .position(|&i| self.disc.releases[i].id == s.id)?;
            // Izgarada aynı satırdaki kartların üst kenarı aynıdır; satırın altı aranır.
            let bottom = tops[i..].iter().find(|&&t| t > tops[i]);
            Some(bottom.map_or(tops[i], |&b| (tops[i] + s.down).min(b)))
        });
        if let Some(y) = found {
            return (y, true);
        }
        let end = (tops.last().copied().unwrap_or(0.0) - self.h).max(0.0);
        (back.y.min(end), back.at.is_none() && back.y <= end)
    }

    /// Ekrandaki sırayla, şarkıları yüklü yayınların düz listedeki satırları.
    pub(super) fn shown_rows(&self) -> Vec<usize> {
        self.layout
            .order
            .iter()
            .filter_map(|&i| self.book.span(&self.disc.releases[i].id))
            .flatten()
            .collect()
    }

    fn metrics(ui: &AppWindow) -> BlockMetrics {
        let d = ui.global::<DiscoState>();
        BlockMetrics {
            head: d.get_head_h(),
            row: d.get_row_h(),
            gap: d.get_block_gap(),
        }
    }

    /// Yayının altında ayrılan satır sayısı: şarkıları, hata satırı ya da yer tutucular.
    fn rows_of(&self, r: &AlbumSummary) -> usize {
        match self.book.span(&r.id) {
            Some(s) => s.len(),
            None if self.queue.failed(&r.id) => 1,
            None => placeholder_rows(r.kind),
        }
    }

    fn make_tops(&self, ui: &AppWindow, order: &[usize]) -> Vec<f32> {
        let d = ui.global::<DiscoState>();
        if d.get_grid() {
            grid_tops(
                order.len(),
                usize::try_from(d.get_cols()).unwrap_or(1),
                d.get_cell_h(),
            )
        } else {
            let rows = order.iter().map(|&i| self.rows_of(&self.disc.releases[i]));
            block_tops(rows, Self::metrics(ui))
        }
    }

    /// Sıradaki sayfa şimdi istenmeli mi. `all`: sıralama ya da arama listenin tamamını ister.
    fn wants_more(&self, all: bool) -> bool {
        if self.page_loading || self.page_failed || !self.fresh || self.disc.next.is_none() {
            return false;
        }
        let end = self.layout.tops.last().copied().unwrap_or(0.0);
        // Dönülecek yayın daha gelmemiş bir sayfada olabilir.
        all || self.returning.is_some() || self.y + self.h + NEAR_END > end
    }

    fn remember_session(&mut self) {
        if self.fresh {
            let id = self.id.clone();
            self.sessions.retain(|(k, _)| *k != id);
            self.sessions.push_back((id, self.disc.clone()));
            if self.sessions.len() > REMEMBERED {
                self.sessions.pop_front();
            }
        }
    }
}

impl PagesCtl {
    // --- Giriş, çıkış, yer ---

    /// Rota değişiyor: kalınan yer saklanır, yarım kalan şarkı istekleri bırakılır.
    pub(super) fn artist_leave(&mut self, same_artist: bool, view: ArtistView) {
        if same_artist && view == self.artist.view {
            return;
        }
        let Some(ui) = self.ui() else { return };
        let d = ui.global::<DiscoState>();
        let a = &mut self.artist;
        // Ana sayfa ve beğenilenler diskografinin yerini değiştirmez.
        let disco = if a.view == ArtistView::Discography {
            if !a.layout.order.is_empty() {
                a.observe_visible(&d);
            }
            a.returning.take().unwrap_or_else(|| {
                ArtistCtl::position(&a.layout, &a.disc.releases, d.get_disco_y().max(0.0))
            })
        } else {
            a.places
                .iter()
                .find(|(k, _)| *k == a.id)
                .map(|(_, p)| p.disco.clone())
                .unwrap_or_default()
        };
        let place = Place {
            main_y: d.get_main_y(),
            disco,
            liked_y: d.get_liked_y(),
            expanded: d.get_expanded(),
            preview: d.get_preview_filter(),
            filter: d.get_filter(),
            sort: d.get_sort(),
            query: d.get_query(),
        };
        let id = a.id.clone();
        a.places.retain(|(k, _)| *k != id);
        a.places.push_back((id, place));
        if a.places.len() > REMEMBERED {
            a.places.pop_front();
        }
        if !same_artist {
            self.artist_stop_tracks();
            // Bırakılan isteğin yanıtı çoktan kuyruğa girmiş olabilir.
            self.artist.seq += 1;
            if let Some(t) = self.artist.page_task.take() {
                t.abort();
                self.artist.page_loading = false;
            }
        }
    }

    fn artist_stop_tracks(&mut self) {
        let a = &mut self.artist;
        a.queue.cancel();
        a.track_tasks.drain(..).for_each(|t| t.abort());
        a.pending = None;
    }

    /// Sanatçı rotasına girildi. `opened`: sayfa yeni açılıyor (yalnız görünüm değişmiyor).
    pub(super) fn artist_enter(&mut self, id: &str, view: ArtistView, opened: bool, back: bool) {
        let Some(ui) = self.ui() else { return };
        if !opened && view == self.artist.view && self.artist.id == id {
            return;
        }
        let d = ui.global::<DiscoState>();
        if self.artist.id != id {
            self.artist_stop_tracks();
            let a = &mut self.artist;
            a.id = id.to_string();
            a.name.clear();
            a.seq += 1;
            let known = a.sessions.iter().find(|(k, _)| k == id);
            a.fresh = known.is_some();
            let disc = known.map(|(_, d)| d.clone()).unwrap_or_default();
            a.set_disc(disc);
            a.shelf_full = false;
            a.page_loading = false;
            a.page_failed = false;
            a.book.clear();
            a.models.clear();
            self.lists.remove(RELEASE_LIST);
            self.lists.remove(LIKED_LIST);
            d.set_items(vec_model(Vec::new()));
            d.set_shown(0);
            d.set_content_h(0.0);
            d.set_liked_count(0);
            d.set_liked_tracks(vec_model(Vec::new()));
            d.set_hero(false);
            d.set_audience_line(SharedString::new());
        }
        // Görünüm değişti: öncekinin seçimi görünmeden kalmasın.
        self.multi_selection.clear();
        self.publish_multi_selection();
        if opened {
            self.artist.shown = false;
            self.artist.saved_at = None;
            d.set_note(SharedString::new());
        }
        // Geri dönüşte her şey bırakıldığı gibi; ileri açılışta görünüm baştan başlar.
        let kept = self
            .artist
            .places
            .iter()
            .find(|(k, _)| k == id)
            .map(|(_, p)| p.clone())
            .filter(|_| back || !opened);
        let mut place = kept.unwrap_or_default();
        if !back {
            match view {
                ArtistView::Main => {}
                ArtistView::Discography => {
                    // "Tümünü göster" önizlemedeki süzgeçle açılır.
                    place.filter = place.preview;
                    place.sort = 0;
                    place.query = SharedString::new();
                    place.disco = Return::default();
                }
                ArtistView::Liked => place.liked_y = 0.0,
            }
        }
        if view != ArtistView::Discography {
            self.artist_stop_tracks();
        }
        d.set_expanded(place.expanded);
        d.set_preview_filter(place.preview);
        d.set_filter(place.filter);
        d.set_sort(place.sort);
        d.set_query(place.query);
        d.set_main_y(place.main_y);
        d.set_disco_y(place.disco.y);
        d.set_disco_target(place.disco.y);
        d.set_liked_y(place.liked_y);
        d.set_view(view.index());
        d.set_restore_seq(d.get_restore_seq().wrapping_add(1));
        self.artist.view = view;
        self.artist.y = place.disco.y;
        self.artist.returning =
            (view == ArtistView::Discography && place.disco.y > 0.0).then_some(place.disco);
        self.artist_publish();
        self.artist_rearrange(false);
        if !opened {
            self.artist_load_liked();
        }
    }

    // --- Yükleme ---

    /// Diskografinin ilk sayfası (sanatçı sayfasıyla aynı anda; ikisi birbirini beklemez).
    pub(super) fn artist_load(&mut self) {
        if !self.artist.fresh {
            self.artist_request_page(true);
        }
    }

    /// Ağ istemcisi hazır (ya da kurulamadı): ondan önce açılmış sanatçı sayfasının bekleyen
    /// istekleri. Sayfanın kendisi depo yanıtından sonra zaten gelmiş olabilir; diskografi onu
    /// beklemez.
    pub(super) fn artist_core_settled(&mut self) {
        if self.route.0 == Page::Artist {
            self.artist_load();
            self.artist_start_tracks();
        }
    }

    /// "Yeniden dene" ağ istemcisini yeniden kuruyor: diskografi de hatada değil, bekliyor.
    pub(super) fn artist_core_retry(&mut self) {
        if self.route.0 == Page::Artist {
            self.artist.page_failed = false;
            self.artist_publish();
        }
    }

    /// Kayıtlı sanatçı varsa hemen gösterilir, ardından ağdan tazelenir.
    pub(super) fn artist_fetch(&mut self, seq: u64, id: &str) {
        let id = id.to_string();
        self.store(move |st| {
            let artist: Option<SavedArtist> = st
                .cache_get(&artist_key(&id))
                .and_then(|j| serde_json::from_str(&j).ok());
            let disc: Option<Discography> = st
                .cache_get(&releases_key(&id))
                .and_then(|j| serde_json::from_str(&j).ok());
            post_pages(move |p| {
                if seq != p.route_gen || p.artist.id != id {
                    return;
                }
                if let Some(d) = disc.filter(|_| !p.artist.fresh) {
                    let before = p.artist.set_disc(d);
                    p.artist_publish();
                    p.artist_rearrange_from(Some(before));
                }
                if let Some(s) = artist {
                    if !p.detail_is_shown(Page::Artist, &id) {
                        p.artist.saved_at = Some(s.fetched_at);
                        p.detail_loaded(seq, Page::Artist, artist_vm(&s.artist));
                    }
                    p.artist_note(p.dl.offline || p.meta_failed);
                }
                p.load_detail_net(seq, Page::Artist, id, None);
            });
        });
    }

    pub(super) fn artist_save(&mut self, a: &Artist, seq: u64) {
        // Başka sanatçının ya da önceki ziyaretin geç yanıtı ekrana gelmez; notu da silmez.
        let current = seq == self.route_gen && self.route.0 == Page::Artist;
        if current && self.artist.id == a.summary.id {
            self.artist.saved_at = None;
            self.artist_note(false);
        }
        let saved = SavedArtist {
            fetched_at: now_ms() / 1000,
            artist: a.clone(),
        };
        self.store(move |st| {
            if let Ok(json) = serde_json::to_string(&saved)
                && let Err(e) =
                    st.cache_put(&artist_key(&saved.artist.summary.id), &json, SAVED_TTL_SECS)
            {
                warn(format!("sanatçı sayfası saklanamadı: {e:#}"));
            }
        });
    }

    /// Güncellenemeyen sayfada ekrandaki bilginin ne zamandan kaldığı söylenir.
    pub(super) fn artist_note(&mut self, failed: bool) {
        let Some(ui) = self.ui() else { return };
        let text = match self.artist.saved_at.filter(|_| failed) {
            None => String::new(),
            Some(at) => match (now_ms() / 1000 - at).max(0) / 86_400 {
                0 => t("Güncellenemedi. Bugün kaydedilen bilgiler gösteriliyor.").into(),
                n => tn(
                    "Güncellenemedi. {n} gün önce kaydedilen bilgiler gösteriliyor.",
                    n as usize,
                ),
            },
        };
        ui.global::<DiscoState>().set_note(text.into());
    }

    /// `first`: baştan; değilse sıradaki sayfa.
    fn artist_request_page(&mut self, first: bool) {
        if self.artist.page_loading {
            return;
        }
        let token = if first {
            None
        } else {
            self.artist.disc.next.clone()
        };
        if !first && token.is_none() {
            return;
        }
        let Some(meta) = self.meta.clone() else {
            // Ağ hazır olunca `set_meta` sayfayı yeniden yükler.
            self.artist.page_failed = self.meta_failed;
            self.artist_publish();
            return;
        };
        self.artist.page_loading = true;
        self.artist.page_failed = false;
        let (seq, id, yt) = (self.artist.seq, self.artist.id.clone(), meta.yt.clone());
        let task = meta.spawn_abortable(async move {
            let res =
                guarded_abortable(async move { yt.artist_releases(&id, token.as_deref()).await })
                    .await
                    .map_err(|e| e.to_string());
            post_pages(move |p| p.artist_page_loaded(seq, first, res));
        });
        self.artist.page_task = Some(task);
        self.artist_publish();
    }

    pub(super) fn artist_page_loaded(
        &mut self,
        seq: u64,
        first: bool,
        res: Result<ReleasePage, String>,
    ) {
        if seq != self.artist.seq {
            return;
        }
        let a = &mut self.artist;
        a.page_loading = false;
        a.page_task = None;
        let before = match res {
            Err(e) => {
                warn(format!("diskografi alınamadı: {e}"));
                a.page_failed = true;
                None
            }
            Ok(page) => {
                let mut disc = if first {
                    Discography::default()
                } else {
                    a.disc.clone()
                };
                a.fresh = true;
                disc.append(page);
                disc.fetched_at = now_ms() / 1000;
                let before = a.set_disc(disc);
                a.remember_session();
                if first || a.disc.next.is_none() {
                    let (key, saved) = (releases_key(&a.id), a.disc.to_saved());
                    self.store(move |st| {
                        if let Ok(json) = serde_json::to_string(&saved)
                            && let Err(e) = st.cache_put(&key, &json, SAVED_TTL_SECS)
                        {
                            warn(format!("diskografi saklanamadı: {e:#}"));
                        }
                    });
                }
                Some(before)
            }
        };
        self.artist_publish();
        match before {
            Some(before) => self.artist_rearrange_from(Some(before)),
            None => self.artist_rearrange(true),
        }
    }

    /// Sanatçı sayfası çizildi. `refreshed`: yerinde tazelemede yeni abone sayısı.
    pub(super) fn artist_shown(
        &mut self,
        name: &str,
        shelves: Discography,
        refreshed: Option<Option<u64>>,
    ) {
        let a = &mut self.artist;
        a.name = name.to_string();
        a.shown = true;
        let (_, albums, singles) = shelves.counts();
        a.shelf_full = albums >= 10 || singles >= 10;
        if a.disc.releases.is_empty() {
            a.set_disc(shelves);
        }
        if let Some(n) = refreshed {
            self.artist_stats.youtube_subscribers = n;
            self.publish_artist_stats();
        }
        self.artist_publish();
        self.artist_rearrange(true);
        self.artist_load_liked();
    }

    /// Beğeniler değişti: açık sanatçının sayısı ve listesi yenilenir.
    pub(super) fn artist_likes_changed(&self) {
        if self.route.0 == Page::Artist {
            self.artist_load_liked();
        }
    }

    fn artist_load_liked(&self) {
        let (id, name) = (self.artist.id.clone(), self.artist.name.clone());
        if name.is_empty() {
            return;
        }
        self.store(move |st| {
            let tracks = crate::pages::library::liked_for_ui(st)
                .map(|t| liked_by(t, &id, &name))
                .unwrap_or_else(|e| {
                    warn(format!("beğenilenler okunamadı: {e:#}"));
                    Vec::new()
                });
            post_pages(move |p| {
                if p.artist.id == id {
                    p.artist_liked_loaded(tracks);
                }
            });
        });
    }

    fn artist_liked_loaded(&mut self, tracks: Vec<Track>) {
        let Some(ui) = self.ui() else { return };
        let mut rows: Vec<TrackRow> = tracks
            .iter()
            .enumerate()
            .map(|(i, t)| track_row(t, i + 1, self.is_hearted(&track_key(t))))
            .collect();
        self.decorate_rows(&mut rows);
        self.mark_unavailable(&mut rows, &tracks);
        let d = ui.global::<DiscoState>();
        d.set_liked_count(rows.len() as i32);
        d.set_liked_meta(
            crate::pages::detail::join_meta(&[
                crate::pages::detail::count_text(tracks.len()),
                crate::pages::detail::total_duration(&tracks),
            ])
            .into(),
        );
        let shown = d.get_liked_tracks();
        if crate::pages::row_sync::sync_tracks(&shown, rows.clone()).is_none() {
            d.set_liked_tracks(vec_model(rows));
        }
        self.lists.insert(LIKED_LIST, tracks);
    }

    // --- Sanatçı sayfası bölümleri ---

    /// Sayılar, "En son çıkan", önizleme ve durum yazıları.
    fn artist_publish(&mut self) {
        let Some(ui) = self.ui() else { return };
        let a = &self.artist;
        let d = ui.global::<DiscoState>();
        let (all, albums, singles) = a.disc.counts();
        d.set_total(all as i32);
        d.set_album_count(albums as i32);
        d.set_single_count(singles as i32);
        d.set_complete(a.disc.complete());
        d.set_capped(a.disc.capped);
        d.set_loading_more(a.page_loading);
        d.set_page_failed(a.page_failed);
        // 0 yükleniyor, 1 hazır, 2 alınamadı (raflar gösterilir), 3 yayını yok.
        let status = if a.fresh || a.disc.ordered {
            if all == 0 { 3 } else { 1 }
        } else if a.page_failed {
            // Rafı da olmayan sanatçının diskografi sayfası yoktur; hata diye gösterilmez.
            if all == 0 && a.shown { 3 } else { 2 }
        } else {
            0
        };
        d.set_status(status);
        let pick = newest(&a.disc);
        match pick {
            Some(n) => {
                let r = &a.disc.releases[n.index];
                self.keep_art_card(&d.get_latest(), release_card(r), |c| d.set_latest(c));
                // Kayıtlı bilgi eskimiş olabilir: kesin konuşulmaz.
                d.set_latest_certain(n.certain && a.fresh);
                d.set_latest_status(1);
            }
            None => {
                d.set_latest(CardItem::default());
                d.set_latest_status(if status == 0 && (all > 0 || !a.shown) {
                    0
                } else if status == 2 && all > 0 {
                    2
                } else {
                    3
                });
            }
        }
        let order = arrange(
            &a.disc.releases,
            ReleaseFilter::from_index(d.get_preview_filter()),
            ReleaseSort::Newest,
            "",
        );
        // Gelecek yayınların yeri: raf doluysa önizleme sonunda dolacaktır.
        d.set_preview_reserve(if status == 0 && (a.shelf_full || !a.shown) {
            PREVIEW_MAX as i32
        } else {
            order.len().min(PREVIEW_MAX) as i32
        });
        let cards: Vec<CardItem> = order
            .iter()
            .take(PREVIEW_MAX)
            .map(|&i| release_card(&a.disc.releases[i]))
            .collect();
        let model = d.get_preview();
        if model.row_count() == cards.len() {
            for (i, c) in cards.into_iter().enumerate() {
                let old = model.row_data(i).unwrap_or_default();
                self.keep_art_card(&old, c, |c| model.set_row_data(i, c));
            }
        } else {
            d.set_preview(vec_model(cards));
        }
    }

    /// Kart değişmediyse yazmaz (kapağı kaybolmasın); değiştiyse bellekteki kapakla yazar.
    fn keep_art_card(&self, old: &CardItem, mut new: CardItem, set: impl FnOnce(CardItem)) {
        if old.id == new.id && old.title == new.title && old.subtitle == new.subtitle {
            return;
        }
        if old.art_url == new.art_url {
            new.art = old.art.clone();
        }
        set(new);
    }

    pub(super) fn artist_card_art(&self, ui: &AppWindow, url: &str, img: &Image) {
        let d = ui.global::<DiscoState>();
        let mut latest = d.get_latest();
        if latest.art_url == url {
            latest.art = img.clone();
            d.set_latest(latest);
        }
        fill(&d.get_preview(), url, img, |c| &c.art_url, |c, i| c.art = i);
        fill(
            &d.get_items(),
            url,
            img,
            |r| &r.card.art_url,
            |r, i| r.card.art = i,
        );
    }

    pub(super) fn artist_strip_art(&self, ui: &AppWindow) {
        let d = ui.global::<DiscoState>();
        let mut latest = d.get_latest();
        latest.art = Image::default();
        d.set_latest(latest);
        strip_cards(&d.get_preview());
        strip_tracks(&d.get_liked_tracks());
        strip(
            &d.get_items(),
            |r| r.card.art.size().width > 0,
            |r| r.card.art = Image::default(),
        );
    }

    /// Kalp, indirme ve kişisel işaretlerin yazıldığı şarkı modelleri.
    pub(super) fn artist_track_models(&self, ui: &AppWindow) -> Vec<ModelRc<TrackRow>> {
        let mut v: Vec<ModelRc<TrackRow>> = self.artist.models.values().cloned().collect();
        v.push(ui.global::<DiscoState>().get_liked_tracks());
        v
    }

    // --- Diskografi görünümü ---

    /// Süzgeç, sıra, arama ya da görünüm değişti. `keep`: görünen yayın yerinde kalsın.
    fn artist_rearrange(&mut self, keep: bool) {
        if self.artist.view != ArtistView::Discography {
            return;
        }
        let a = &mut self.artist;
        let layout = std::mem::take(&mut a.layout);
        let before = keep.then(|| Before {
            releases: a.disc.releases.clone(),
            layout,
        });
        self.artist_rearrange_from(before);
    }

    /// Arayüzden süzgeç, sıra, arama ya da görünüm değişti: liste baştan gösterilir (şarkılar
    /// da eski yer için değil üsttekiler için istenir).
    fn artist_reorder(&mut self) {
        self.artist.y = 0.0;
        self.artist.returning = None;
        self.artist_rearrange(false);
    }

    fn artist_rearrange_from(&mut self, before: Option<Before>) {
        let Some(ui) = self.ui() else { return };
        if self.artist.view != ArtistView::Discography {
            return;
        }
        let d = ui.global::<DiscoState>();
        let a = &mut self.artist;
        let order = arrange(
            &a.disc.releases,
            ReleaseFilter::from_index(d.get_filter()),
            ReleaseSort::from_index(d.get_sort()),
            &d.get_query(),
        );
        let tops = a.make_tops(&ui, &order);
        let (mut same, mut to, mut placed) = (false, a.y, false);
        if let Some(Before {
            releases: old,
            layout,
        }) = before
        {
            // Pencere 80 px'de bir yenilenir. Boş listenin sıfırı kalınan yer sayılmaz.
            if !layout.order.is_empty() {
                placed = true;
                a.observe_visible(&d);
                to = a.y;
            }
            same = layout.order == order
                && order
                    .iter()
                    .all(|&i| old.get(i).is_some_and(|r| *r == a.disc.releases[i]));
            if placed && a.y > 0.0 && a.returning.is_none() {
                if !same && a.fresh && a.disc.next.is_some() {
                    // Yenilemede görünen yayın sonraki sayfada olabilir. Geri dönüşteki
                    // gibi, bulunana kadar aynı yayın ve satır içi konum beklenir.
                    a.returning = Some(ArtistCtl::position(&layout, &old, a.y));
                } else {
                    let ids = |order: &[usize], rel: &[AlbumSummary]| -> Vec<String> {
                        order.iter().map(|&i| rel[i].id.clone()).collect()
                    };
                    to = anchor_y(
                        &ids(&layout.order, &old),
                        &layout.tops,
                        &ids(&order, &a.disc.releases),
                        &tops,
                        a.y,
                    );
                }
            }
            if same {
                a.layout.items = layout.items;
                a.layout.range = layout.range;
            }
        }
        if !order.is_empty()
            && let Some(back) = a.returning.take()
        {
            let (y, done) = a.return_to(&back, &order, &tops);
            to = y;
            let last = a.page_failed || (a.fresh && a.disc.next.is_none());
            a.returning = (!done && !last).then_some(back);
        }
        d.set_shown(order.len() as i32);
        // Yer konmadan önce: liste, yüksekliği kadar kayabilir.
        d.set_content_h(tops.last().copied().unwrap_or(0.0));
        // İlk dizilişte liste sıfırda duruyor olabilir; istenen yer değişmese de yeniden konur.
        // Yer sıfıra döndüyse arayüzde de sıfırlanır.
        let moved = (to - a.y).abs() > 0.5 || (!placed && to > 0.0);
        a.y = to;
        if moved {
            d.set_disco_y(to);
            d.set_disco_target(to);
            d.set_restore_seq(d.get_restore_seq().wrapping_add(1));
        }
        a.layout.order = order;
        a.layout.tops = tops;
        // Süzülüp giden şarkı seçili kalmaz.
        if self.multi_list == RELEASE_LIST && !self.multi_selection.rows().is_empty() {
            self.multi_selection.retain(&self.artist.shown_rows());
            self.publish_multi_selection();
        }
        self.artist_window(!same);
    }

    /// Görünür aralık: `y` kaydırma, `h` görünür yükseklik.
    fn artist_viewport(&mut self, y: f32, h: f32) {
        // Liste istenen yere daha gitmedi: bildirdiği kendi kırpmasıdır, kaydırma değil.
        let stale = self.ui().is_some_and(|ui| {
            let d = ui.global::<DiscoState>();
            d.get_restored_seq() != d.get_restore_seq()
        });
        let a = &mut self.artist;
        // Liste daha gelmedi: boş sayfanın sıfırı kalınan yerin yerine geçmez.
        if a.layout.order.is_empty() {
            a.h = h;
        } else if !stale {
            a.observe(y, h);
        }
        self.artist_window(false);
    }

    /// Yalnız görünür alandaki (ve payındaki) yayınlar modelde durur; kaydırınca uçlardan
    /// eklenip çıkarılır. `reset`: sıra değişti, pencere baştan kurulur.
    fn artist_window(&mut self, reset: bool) {
        let Some(ui) = self.ui() else { return };
        if self.artist.view != ArtistView::Discography {
            return;
        }
        let d = ui.global::<DiscoState>();
        let grid = d.get_grid();
        let a = &self.artist;
        let h = if a.h > 0.0 { a.h } else { 900.0 };
        let cols = usize::try_from(d.get_cols()).unwrap_or(1).max(1);
        let range = |over: f32| {
            if grid {
                grid_window(a.layout.order.len(), cols, d.get_cell_h(), a.y, h, over)
            } else {
                window(&a.layout.tops, a.y, h, over)
            }
        };
        let (new, visible) = (range(OVERSCAN), range(0.0));
        let old = a.layout.range.clone();
        let model = match &a.layout.items {
            Some(m) if !reset && new.start < old.end && old.start < new.end => {
                let m = m.clone();
                for _ in old.start..new.start {
                    m.remove(0);
                }
                for _ in new.end..old.end {
                    m.remove(m.row_count() - 1);
                }
                for i in (new.start..old.start).rev() {
                    m.insert(0, self.release_item(i));
                }
                for i in old.end..new.end {
                    m.push(self.release_item(i));
                }
                for (row, i) in new.clone().enumerate() {
                    let mut want = self.release_item(i);
                    let Some(have) = m.row_data(row) else {
                        continue;
                    };
                    want.card.art = have.card.art.clone();
                    if want != have {
                        m.set_row_data(row, want);
                    }
                }
                m
            }
            _ => {
                let m = Rc::new(VecModel::from(
                    new.clone()
                        .map(|i| self.release_item(i))
                        .collect::<Vec<_>>(),
                ));
                d.set_items(m.clone().into());
                m
            }
        };
        self.artist.layout.items = Some(model);
        self.artist.layout.range = new.clone();
        if !grid {
            // Önce ekrandakiler, sonra pay.
            let a = &mut self.artist;
            let missing: Vec<String> = visible
                .clone()
                .chain(new.filter(|i| !visible.contains(i)))
                .map(|i| a.disc.releases[a.layout.order[i]].id.clone())
                .filter(|id| a.book.span(id).is_none())
                .collect();
            a.queue.show(missing);
            self.artist_start_tracks();
        }
        self.artist_more_if_needed();
    }

    fn release_item(&self, pos: usize) -> ReleaseItem {
        let a = &self.artist;
        let index = a.layout.order[pos];
        let r = &a.disc.releases[index];
        let span = a.book.span(&r.id);
        let tracks = self.release_tracks(&r.id);
        let mut line = vec![release_line(r)];
        if !tracks.is_empty() {
            line.push(crate::pages::detail::count_text(tracks.len()));
            line.push(crate::pages::detail::total_duration(tracks));
        }
        let (dl_state, dl_progress) = self.release_download(tracks);
        ReleaseItem {
            card: release_card(r),
            pos: pos as i32,
            index: index as i32,
            y: a.layout.tops[pos],
            line: crate::pages::detail::join_meta(&line).into(),
            status: match &span {
                Some(_) => 1,
                None if a.queue.failed(&r.id) => 2,
                None => 0,
            },
            rows: a.rows_of(r) as i32,
            tracks: a.models.get(&r.id).cloned().unwrap_or_default(),
            first: span.map_or(0, |s| s.start as i32),
            plays: tracks.iter().any(|t| t.view_count.is_some()),
            dl_state,
            dl_progress,
        }
    }

    fn release_tracks(&self, id: &str) -> &[Track] {
        self.artist
            .book
            .span(id)
            .and_then(|s| self.lists.get(RELEASE_LIST)?.get(s))
            .unwrap_or(&[])
    }

    fn release_download(&self, tracks: &[Track]) -> (i32, f32) {
        if tracks.is_empty() {
            return (0, 0.0);
        }
        let keys: Vec<String> = tracks.iter().map(track_key).collect();
        let vm = self.dl.tracker.button(keys.iter().map(String::as_str));
        (vm.state.index(), vm.progress)
    }

    pub(super) fn artist_refresh_downloads(&self) {
        let Some(m) = &self.artist.layout.items else {
            return;
        };
        for i in 0..m.row_count() {
            let Some(mut r) = m.row_data(i) else { continue };
            let (state, progress) = self.release_download(self.release_tracks(&r.card.id));
            if r.dl_state != state || (r.dl_progress - progress).abs() > 0.001 {
                r.dl_state = state;
                r.dl_progress = progress;
                m.set_row_data(i, r);
            }
        }
    }

    /// Sonraki sayfa: listenin sonuna yaklaşınca; ada ya da eskiye göre sıralarken ve ararken
    /// ise hepsi gerekir.
    fn artist_more_if_needed(&mut self) {
        let Some(ui) = self.ui() else { return };
        let d = ui.global::<DiscoState>();
        let all = d.get_sort() != 0 || !d.get_query().trim().is_empty();
        if self.artist.wants_more(all) {
            self.artist_request_page(false);
        }
    }

    // --- Yayın şarkıları ---

    fn artist_start_tracks(&mut self) {
        if self.meta.is_none() && !self.meta_failed && !self.dl.offline {
            // İstemci daha kurulmadı: şarkılar "alınamadı" sayılmaz, `artist_core_settled`
            // başlatır.
            return;
        }
        for id in self.artist.queue.start() {
            let generation = self.artist.queue.generation();
            if let Some(vm) = self.cached_detail(&(Page::Album, id.clone())) {
                post_pages(move |p| p.release_tracks_loaded(generation, id, Some(vm.tracks)));
                continue;
            }
            let Some(meta) = self.meta.clone().filter(|_| !self.dl.offline) else {
                self.release_tracks_local(generation, id);
                continue;
            };
            let yt = meta.yt.clone();
            let task = meta.spawn_abortable(async move {
                let key = id.clone();
                let res = guarded_abortable(async move { yt.album(&key).await }).await;
                post_pages(move |p| match res {
                    Ok(a) => p.release_tracks_loaded(generation, id, Some(a.tracks)),
                    Err(e) => {
                        warn(format!("yayının şarkıları alınamadı: {e}"));
                        p.release_tracks_local(generation, id);
                    }
                });
            });
            self.artist.track_tasks.retain(|t| !t.is_finished());
            self.artist.track_tasks.push(task);
        }
    }

    /// Ağ yok: indirilmişse yerel kayıt.
    fn release_tracks_local(&mut self, generation: u64, id: String) {
        self.store(move |st| {
            let local = st
                .download_collection_detail(CollectionKind::Album, &id)
                .map(|(_, t)| t);
            post_pages(move |p| p.release_tracks_loaded(generation, id, local));
        });
    }

    fn release_tracks_loaded(&mut self, generation: u64, id: String, tracks: Option<Vec<Track>>) {
        let tracks = tracks.filter(|t| !t.is_empty());
        if !self.artist.queue.finish(generation, &id, tracks.is_some()) {
            return;
        }
        if let Some(tracks) = tracks {
            let mut rows: Vec<TrackRow> = tracks
                .iter()
                .enumerate()
                .map(|(i, t)| track_row(t, i + 1, self.is_hearted(&track_key(t))))
                .collect();
            self.decorate_rows(&mut rows);
            self.mark_unavailable(&mut rows, &tracks);
            let flat = self.lists.entry(RELEASE_LIST).or_default();
            self.artist.book.insert(&id, flat, tracks);
            self.artist.models.insert(id.clone(), vec_model(rows));
        }
        self.artist_rearrange(true);
        if let Some((_, action)) = self.artist.pending.take_if(|(p, _)| *p == id) {
            if self.release_tracks(&id).is_empty() {
                toast(t("Şarkılar yüklenemedi"));
            } else {
                self.release_act(&id, action);
            }
        }
    }

    fn release_at(&self, index: i32) -> Option<&AlbumSummary> {
        self.artist.disc.releases.get(usize::try_from(index).ok()?)
    }

    fn release_retry(&mut self, index: i32) {
        let Some(id) = self.release_at(index).map(|r| r.id.clone()) else {
            return;
        };
        self.artist.queue.retry(&id);
        self.artist_rearrange(true);
    }

    /// Kaydet ya da İndir: şarkılar yüklüyse hemen, değilse gelince.
    fn release_button(&mut self, index: i32, action: Pending) {
        let Some(id) = self.release_at(index).map(|r| r.id.clone()) else {
            return;
        };
        if self.release_tracks(&id).is_empty() {
            self.artist.pending = Some((id.clone(), action));
            self.artist.queue.want(&id);
            self.artist_start_tracks();
        } else {
            self.release_act(&id, action);
        }
    }

    fn release_act(&mut self, id: &str, action: Pending) {
        let tracks = self.release_tracks(id).to_vec();
        match action {
            Pending::Save(x, y) => self.pick_playlist(tracks, x, y),
            Pending::Download(x, y) => {
                let title = self
                    .artist
                    .disc
                    .releases
                    .iter()
                    .find(|r| r.id == id)
                    .map(|r| r.title.clone())
                    .unwrap_or_default();
                let target = DlTarget {
                    kind: CollectionKind::Album,
                    id: id.to_string(),
                    title,
                };
                self.dl_click_on(target, tracks, x, y);
            }
        }
    }

    /// Yayının "Çal" düğmesi: yüklü şarkılarla hemen başlar, değilse albüm getirilir.
    fn release_play(&mut self, index: i32) {
        let Some(card) = self.release_at(index).map(release_card) else {
            return;
        };
        let playing = self.ui().is_some_and(|ui| {
            let pg = ui.global::<crate::Pages>();
            pg.get_playing_card_kind() == "album" && pg.get_playing_card_id() == card.id
        });
        match self.artist.book.span(&card.id) {
            Some(s) if !playing => self.play_release_row(s.start),
            _ => self.play_desktop_card(card),
        }
    }

    /// Açık sanatçının yayın kartında sanatçı adı yazmaz; çalma kaydı için adı.
    pub(super) fn release_card_artist(&self, card: &CardItem) -> Option<String> {
        let a = &self.artist;
        (self.route.0 == Page::Artist
            && card.kind == "album"
            && !a.name.is_empty()
            && a.disc.releases.iter().any(|r| r.id == card.id.as_str()))
        .then(|| a.name.clone())
    }

    /// Diskografideki bir şarkı: kuyruk yalnız o yayının şarkılarıdır.
    pub(super) fn play_release_row(&mut self, index: usize) {
        let Some((id, span)) = self
            .artist
            .book
            .locate(index)
            .map(|(id, s)| (id.to_string(), s))
        else {
            return;
        };
        let tracks = self.release_tracks(&id).to_vec();
        let source = QueueSource::Album(id.clone());
        let meta = self
            .artist
            .disc
            .releases
            .iter()
            .find(|r| r.id == id)
            .map(|r| PinMeta {
                title: r.title.clone(),
                subtitle: self.artist.name.clone(),
                art_url: super::super::album_card(r).art_url.to_string(),
            });
        self.record_played(&source, meta.as_ref());
        for cmd in play_context_commands(tracks, index - span.start, source, None) {
            self.send(cmd);
        }
    }

    fn artist_open_view(&mut self, view: ArtistView) {
        if self.route.0 == Page::Artist {
            let route = view.route(&self.route.1);
            self.navigate(Page::Artist, &route);
        }
    }

    fn artist_retry(&mut self) {
        // Ağ katmanı hiç kurulamadıysa önce o; kurulunca sayfa yeniden yüklenir.
        if self.retry_core() {
            return;
        }
        if self.artist.page_failed {
            self.artist.page_failed = false;
            // Kayıttan gelen ya da yarıda kalan listede devam anahtarı geçersiz olabilir.
            let first = !self.artist.fresh || self.artist.disc.next.is_none();
            self.artist_request_page(first);
        }
        if self.artist.saved_at.is_some() {
            self.reload_detail();
        }
    }
}

pub(super) fn wire(ui: &AppWindow) {
    let d = ui.global::<DiscoState>();
    d.on_viewport(|y, h| with_pages(|p| p.artist_viewport(y, h)));
    d.on_rearrange(|| with_pages(|p| p.artist_reorder()));
    d.on_measured(|| with_pages(|p| p.artist_rearrange(true)));
    d.on_preview_changed(|| with_pages(|p| p.artist_publish()));
    d.on_show_all(|| with_pages(|p| p.artist_open_view(ArtistView::Discography)));
    d.on_show_liked(|| with_pages(|p| p.artist_open_view(ArtistView::Liked)));
    d.on_retry(|| with_pages(|p| p.artist_retry()));
    d.on_retry_tracks(|i| with_pages(|p| p.release_retry(i)));
    d.on_play(|i| with_pages(|p| p.release_play(i)));
    d.on_save(|i, x, y| with_pages(|p| p.release_button(i, Pending::Save(x, y))));
    d.on_download(|i, x, y| with_pages(|p| p.release_button(i, Pending::Download(x, y))));
    d.on_play_liked(|shuffle| {
        with_pages(|p| {
            let n = p.lists.get(LIKED_LIST).map_or(0, Vec::len);
            let start = if shuffle { random_index(n) } else { 0 };
            p.play_list(LIKED_LIST, start, shuffle.then_some(true));
        });
    });
}

#[cfg(all(test, not(target_os = "android")))]
#[path = "artist_tests.rs"]
mod tests;
