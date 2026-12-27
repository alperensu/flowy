//! Kitaplık → Cihazlarımdan: bağlı bilgisayarların aynadaki şarkı ve listeleri (salt okunur),
//! çalınabilir (`provider = "lan"`), şarkı başına "Çevrimdışı indir" ve ilerleme.
//! Ağ ve veritabanı okuması arayüz iş parçacığında yapılmaz.

use std::collections::HashMap;

use flowy_plugin_api::Track;
use flowy_store::{LanHostRecord, split_lan_track_id};
use slint::{ComponentHandle, Model};

use super::{PagesCtl, PlaylistSort, lan_sort_setting, post_pages, sorted_order, toast, vec_model};
use crate::i18n::{t, tf, tn};
use crate::pages::detail::DetailVm;
use crate::pages::downloads::{DL_ACTIVE, DL_DONE, DL_NONE};
use crate::pages::library::{lan_host_card, lan_list_card};
use crate::pages::{LanView, Page, PlaylistRoute};
use crate::{DetailState, LibraryState};

type LanCardData = (
    LanHostRecord,
    u64,
    Vec<flowy_store::MirrorPlaylist>,
    std::collections::HashMap<String, String>,
);

/// Açık bilgisayar sayfası, bilgisayardaki sırasıyla. Ekrandaki satırlar ve satır kimlikleri her
/// zaman birlikte ve aynı `order`dan kurulur: aynı şarkının kopyaları sıralamada da karışmaz.
pub(super) struct LanListView {
    vm: DetailVm,
    /// Şarkılarla aynı sırada giriş kimlikleri (yalnız çalma listesinde).
    uids: Option<Vec<Option<String>>>,
    /// Ekrandaki satır → `vm.tracks` dizini.
    order: Vec<usize>,
}

/// Bir sayfanın okunan içeriği.
pub(super) struct LanPage {
    name: String,
    tracks: Vec<Track>,
    uids: Option<Vec<Option<String>>>,
    /// Kayıtlı sıralama (yalnız sayfa ilk açılırken geçerlidir).
    sort: PlaylistSort,
}

/// Sayfanın aynadaki satırları ve kayıtlı sıralaması (arayüz iş parçacığı dışında).
pub(super) fn read_lan_page(
    rx: &flowy_lan::LanReceiver,
    host: &str,
    view: &LanView,
    sort_key: &str,
) -> anyhow::Result<LanPage> {
    let mut uids: Option<Vec<Option<String>>> = None;
    let (name, tracks) = match view {
        LanView::All => {
            let mut all = Vec::new();
            let mut after: Option<String> = None;
            loop {
                let page = rx.tracks(host, after.as_deref(), PAGE_ROWS)?;
                let n = page.len();
                after = page
                    .last()
                    .and_then(|t| split_lan_track_id(&t.id))
                    .map(|(_, t)| t.to_string());
                all.extend(page);
                if n < PAGE_ROWS || all.len() >= MAX_ROWS || after.is_none() {
                    break;
                }
            }
            (t("Tüm şarkılar").to_string(), all)
        }
        LanView::Likes => (t("Beğeniler").to_string(), rx.liked_tracks(host)?),
        LanView::Playlist(id) => {
            let name = rx
                .playlists(host)?
                .into_iter()
                .find(|p| &p.playlist_id == id)
                .map(|p| p.name)
                .unwrap_or_default();
            // Satırlar ve giriş kimlikleri tek okumadan gelir.
            let rows = rx.playlist_rows(host, id)?;
            uids = Some(rows.iter().map(|(_, u)| u.clone()).collect());
            (name, rows.into_iter().map(|(t, _)| t).collect())
        }
    };
    Ok(LanPage {
        name,
        tracks,
        uids,
        sort: rx.store().get(sort_key).unwrap_or_default(),
    })
}

/// Kitaplık süzgeci: "Cihazlarımdan".
pub(super) const LAN_FILTER: i32 = 6;
/// Bir sayfada en çok bu kadar şarkı okunur.
const PAGE_ROWS: usize = 500;
const MAX_ROWS: usize = 50_000;

impl PagesCtl {
    /// Kitaplık → Cihazlarımdan: bağlı bilgisayar kartları (bilgisayar, listeleri, beğenileri).
    pub(super) fn load_lan_cards(&mut self) {
        let seq = self.route_gen;
        if let Some(ui) = self.ui() {
            let l = ui.global::<LibraryState>();
            if l.get_items().row_count() == 0 {
                l.set_status(0);
            }
        }
        let Some(service) = crate::pages::devices::service() else {
            // Hizmet henüz kurulmadı (açılış): boş durum.
            self.show_lan_cards(seq, Vec::new());
            return;
        };
        std::thread::spawn(move || {
            let st = service.receiver().store().clone();
            // Kartlar (görüntü içerir) arayüz iş parçacığında kurulur; burada yalnız veri.
            let data: Vec<LanCardData> = st
                .lan_hosts()
                .unwrap_or_default()
                .into_iter()
                .map(|h| {
                    let count = st.lan_mirror_track_count(&h.host_id).unwrap_or(0);
                    let lists: Vec<_> = st
                        .lan_mirror_playlists(&h.host_id)
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|l| flowy_store::is_lan_list_id(&l.playlist_id))
                        .collect();
                    let covers = crate::pages::library::lan_covers(&st, &h.host_id, &lists);
                    (h, count, lists, covers)
                })
                .collect();
            post_pages(move |p| {
                let mut cards = Vec::new();
                for (h, count, lists, covers) in &data {
                    cards.push(lan_host_card(h, *count));
                    for l in lists {
                        let cover = covers.get(&l.playlist_id).map_or("", String::as_str);
                        cards.push(lan_list_card(h, l, cover));
                    }
                }
                p.show_lan_cards(seq, cards)
            });
        });
    }

    fn show_lan_cards(&mut self, seq: u64, cards: Vec<crate::CardItem>) {
        if seq != self.route_gen || self.route.0 != Page::Library {
            return;
        }
        let Some(ui) = self.ui() else { return };
        let l = ui.global::<LibraryState>();
        if l.get_filter() != LAN_FILTER {
            return;
        }
        l.set_status(if cards.is_empty() { 3 } else { 1 });
        l.set_items(vec_model(cards));
    }

    /// Bağlı bir bilgisayarın şarkıları, listesi ya da beğenileri.
    pub(super) fn load_lan_page(&mut self, seq: u64, host: String, view: LanView) {
        let Some(service) = self.lan_service() else {
            self.detail_failed(seq, "Cihaz paylaşımı henüz hazır değil.");
            return;
        };
        crate::pages::devices::refresh_host_if_old(&host);
        let sort_key = lan_sort_setting(&self.route.1);
        std::thread::spawn(move || {
            let rx = service.receiver();
            // Sayfa açılınca başarısız olanlar bir kez daha denenir ("Tekrar dene").
            if crate::account_edit::playlist_editable(rx.store(), &host) {
                // Bilgisayarın bilerek reddettikleri bir gün sonra bırakılır; geçici
                // nedenlerle başarısız olanlar yeniden denenir.
                let now_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
                let _ = rx
                    .store()
                    .lan_outbox_discard_stale_failed(&host, now_ms, 86_400_000);
                if rx.store().lan_outbox_retry_failed(&host).unwrap_or(0) > 0 {
                    crate::lan_live::kick();
                }
            }
            let Ok(Some(rec)) = rx.store().lan_host(&host) else {
                post_pages(move |p| p.detail_gone(seq, "Bu bilgisayarla bağlantı artık yok."));
                return;
            };
            let res = read_lan_page(rx, &host, &view, &sort_key);
            // Çevrimdışı kopyalar: tamamlananlar "indirildi" görünür.
            let done: HashMap<String, (i32, f32)> = rx
                .offline_rows(Some(&host))
                .unwrap_or_default()
                .into_iter()
                .filter(|r| r.state == flowy_store::OFFLINE_COMPLETE)
                .map(|r| {
                    (
                        // `provider:id` (çekirdeğin `track_key` biçimi).
                        format!(
                            "{}:{}",
                            flowy_store::LAN_PROVIDER,
                            flowy_store::lan_track_id(&r.host_id, &r.track_id)
                        ),
                        (DL_DONE, 1.0),
                    )
                })
                .collect();
            post_pages(move |p| match res {
                Ok(page) => p.show_lan_page(seq, rec, view, page, done),
                Err(e) => p.detail_failed(seq, &format!("{e:#}")),
            });
        });
    }

    pub(super) fn show_lan_page(
        &mut self,
        seq: u64,
        rec: LanHostRecord,
        view: LanView,
        page: LanPage,
        done: HashMap<String, (i32, f32)>,
    ) {
        if seq != self.route_gen {
            return;
        }
        let LanPage {
            name,
            tracks,
            uids,
            sort,
        } = page;
        // Tamamlanmış kopyaları işaretle; iniyorlar ellerinde kalır.
        for (k, v) in done {
            self.lan_dl.entry(k).or_insert(v);
        }
        let Some(ui) = self.ui() else { return };
        let total = tracks.len();
        let account_status = self
            .lan_service()
            .map(|s| crate::account_edit::status_line(s.receiver().store(), &rec.host_id))
            .unwrap_or_default();
        let status = if !account_status.is_empty() {
            account_status.as_str()
        } else if rec.stale {
            t("Son yenileme tamamlanamadı; son bilinen liste gösteriliyor")
        } else if rec.refreshed_at.is_none() {
            t("Henüz eşitlenmedi")
        } else {
            ""
        };
        let mut meta = vec![tn("{n} şarkı", total)];
        if let Some(at) = rec.refreshed_at {
            meta.push(tf(
                "Son eşitleme: {when}",
                &[(
                    "when",
                    &flowy_store::format_local(
                        at.saturating_mul(1000),
                        flowy_store::local_utc_offset_min(),
                    ),
                )],
            ));
        }
        let view_is_playlist = matches!(view, LanView::Playlist(_));
        // Eski liste uyarısı kısaltılmasın diye başlığın altındaki satırda gösterilir.
        let title = match view {
            LanView::All => rec.label.clone(),
            _ => name,
        };
        // Liste ve beğeni sayfasının kapağı kartıyla aynı kural (ilk şarkıların kapakları);
        // tüm şarkılar sayfası ve kapağı olmayanlar bilgisayar simgesinde kalır.
        let art_url = if matches!(view, LanView::All) {
            String::new()
        } else {
            crate::pages::mosaic_art_url(&tracks, crate::pages::LARGE_ART_PX)
        };
        let vm = DetailVm {
            art_url,
            eyebrow: t("Cihazlarımdan").to_string(),
            subtitle: match (&view, status.is_empty()) {
                (LanView::All, true) => String::new(),
                (LanView::All, false) => status.to_string(),
                (_, true) => rec.label.clone(),
                (_, false) => format!("{} · {status}", rec.label),
            },
            title,
            meta: meta.join(" · "),
            tracks,
            ..DetailVm::default()
        };
        // Tazelemede ekrandaki sıralama geçerlidir (kaydı sırada olabilir ya da düzenleme kipi
        // listenin kendi sırasını gösteriyordur).
        if self.lan_view.is_none() {
            self.detail_sort = sort;
        }
        ui.global::<DetailState>().set_kind("lanhost".into());
        self.lan_view = Some(LanListView {
            vm,
            uids,
            order: Vec::new(),
        });
        self.show_lan_list();
        // Telefondan düzenlenebilen hesap listesi: başlıkta "…" menüsü (ad değiştir, sil).
        let editable = view_is_playlist
            && PlaylistRoute::parse(&self.route.1).is_some_and(|r| {
                matches!(r, PlaylistRoute::Lan { view: LanView::Playlist(p), .. }
                    if crate::account_edit::list_writable(&p))
            })
            && self.lan_service().is_some_and(|s| {
                let st = s.receiver().store();
                crate::account_edit::playlist_editable(st, &rec.host_id)
                    && crate::account_edit::playlists_supported(st, &rec.host_id)
            });
        let d = ui.global::<DetailState>();
        d.set_account_edit(editable);
        // Ekleme ve çıkarma, taşıma ve ad değiştirmeden eski bir işlemdir.
        d.set_songs_edit(self.account_playlist_route().is_some_and(|(host, _)| {
            self.lan_service().is_some_and(|s| {
                crate::account_edit::host_may_edit_lists(s.receiver().store(), &host)
            })
        }));
    }

    /// Açık bilgisayar sayfasını `detail_sort` sırasında gösterir; satır kimlikleri de aynı
    /// sırayla yenilenir.
    fn show_lan_list(&mut self) {
        let (Some(view), Some(ui)) = (&mut self.lan_view, self.ui.upgrade()) else {
            return;
        };
        let d = ui.global::<DetailState>();
        d.set_sort_field(self.detail_sort.field as i32);
        d.set_sort_descending(self.detail_sort.descending);
        view.order = sorted_order(&view.vm.tracks, self.detail_sort);
        let listed = std::mem::take(&mut view.vm.tracks);
        let mut vm = view.vm.clone();
        vm.tracks = view.order.iter().map(|&i| listed[i].clone()).collect();
        view.vm.tracks = listed;
        let id = self.route.1.clone();
        let rows = match (&view.uids, PlaylistRoute::parse(&id)) {
            (
                Some(uids),
                Some(PlaylistRoute::Lan {
                    host,
                    view: LanView::Playlist(playlist),
                }),
            ) => Some(super::AccountRows {
                host,
                playlist,
                rows: view
                    .order
                    .iter()
                    .zip(&vm.tracks)
                    .map(|(&i, t)| (super::track_key(t), uids.get(i).cloned().flatten()))
                    .collect(),
            }),
            _ => None,
        };
        // Seçim satır kimlikleriyle taşınır: kimlikler satırlarla birlikte değiştikten sonra
        // geri verilir.
        let held = self.selected_ids();
        self.show_detail(Page::Playlist, &id, vm);
        self.account_rows = rows;
        self.restore_selected(held);
    }

    /// Yalnız bu cihazdaki görünüm: bilgisayardaki sıra değişmez.
    pub(super) fn change_lan_sort(&mut self, sort: PlaylistSort) {
        self.detail_sort = sort;
        self.clear_playlist_selection();
        self.detail_shown = None;
        self.show_lan_list();
        self.save_lan_sort(sort);
    }

    fn save_lan_sort(&self, sort: PlaylistSort) {
        let key = lan_sort_setting(&self.route.1);
        self.store(move |st| {
            if let Err(err) = st.set(&key, &sort) {
                crate::warn(format!("liste sıralaması kaydedilemedi: {err:#}"));
                toast(t("Liste sıralaması kaydedilemedi"));
            }
        });
    }

    /// Düzenleme kipi listenin kendi sırasını gösterir; önceki sıralama döner (kendi
    /// sırasındaysa `None`). Kayıt değişmez.
    pub(super) fn lan_edit_begin(&mut self) -> Option<PlaylistSort> {
        if self.lan_view.is_none() || self.detail_sort.is_own_order() {
            return None;
        }
        let old = std::mem::take(&mut self.detail_sort);
        self.show_lan_list();
        Some(old)
    }

    /// Düzenleme bitti, hiçbir satır taşınmadı: eski görünüm geri gelir.
    pub(super) fn lan_edit_end(&mut self, sort: PlaylistSort) {
        self.detail_sort = sort;
        self.show_lan_list();
    }

    /// Düzenlerken bir satır taşındı: listenin kendi sırası artık kayıtlı görünümdür.
    pub(super) fn lan_own_order_saved(&self) {
        self.save_lan_sort(PlaylistSort::default());
    }

    /// Ekrandan hemen kalkan satır tutulan listeden de kalkar.
    pub(super) fn lan_row_removed(&mut self, row: usize) {
        let Some(view) = &mut self.lan_view else {
            return;
        };
        if row >= view.order.len() {
            return;
        }
        let at = view.order.remove(row);
        view.vm.tracks.remove(at);
        if let Some(uids) = &mut view.uids {
            uids.remove(at);
        }
        for i in view.order.iter_mut().filter(|i| **i > at) {
            *i -= 1;
        }
    }

    /// Listenin kendi sırasında bir satır taşındı: `order[yeni] = eski`.
    pub(super) fn lan_rows_moved(&mut self, order: &[usize]) {
        fn place<T: Clone>(v: &mut Vec<T>, order: &[usize]) {
            *v = order.iter().filter_map(|&i| v.get(i).cloned()).collect();
        }
        if let Some(view) = &mut self.lan_view {
            place(&mut view.vm.tracks, order);
            if let Some(uids) = &mut view.uids {
                place(uids, order);
            }
        }
    }

    /// Bir bağlı bilgisayar yenilendi / kaldırıldı / eşleşti: açık sayfalar tazelenir.
    pub fn lan_changed(&mut self) {
        // Bilgisayarın kataloğu yenilendi: telefona indirilmiş ve listesini izleyen
        // listeleri, sayfaları açılmadan, yeni şarkılarını alır.
        self.sync_followed_lists(super::dl_ctl::FollowSync::Lan);
        // Bilgisayarın beğenileri telefonun Beğenilenler'ine karışır: kalpler (satırlar ve Şimdi
        // Çalıyor dahil), açık liste, kitaplık sayacı ve kenar çubuğu.
        self.load_liked();
        if cfg!(target_os = "android") {
            self.reload_library_and_sidebar();
        }
        if self.route == (Page::Playlist, crate::pages::LIKED_ROUTE.to_string()) {
            self.reload_detail();
        }
        if self.route.0 == Page::Library
            && self
                .ui()
                .is_some_and(|ui| ui.global::<LibraryState>().get_filter() == LAN_FILTER)
        {
            self.load_lan_cards();
        }
        if self.route.0 == Page::Playlist
            && let Some(PlaylistRoute::Lan { .. }) = PlaylistRoute::parse(&self.route.1)
        {
            self.reload_detail();
        }
    }

    /// Bir `lan` şarkısının çevrimdışı durumu (indiriliyor, indirildi, hata) ve ilerlemesi.
    pub fn lan_dl_set(&mut self, key: &str, code: i32, progress: f32) {
        if code == DL_NONE {
            self.lan_dl.remove(key);
        } else {
            self.lan_dl.insert(key.to_string(), (code, progress));
        }
        let set: std::collections::HashSet<String> = [key.to_string()].into();
        self.apply_dl_models(Some(&set));
        if code != DL_ACTIVE
            && self.route.0 == Page::Library
            && self
                .ui()
                .is_some_and(|ui| ui.global::<LibraryState>().get_offline_only())
        {
            self.load_offline_library();
        }
    }

    /// Menü için şarkının indirme kodu: `lan` şarkıları çevrimdışı kopyadan, diğerleri indirme
    /// izleyicisinden.
    pub(super) fn menu_dl_code(&self, track: &Track) -> i32 {
        let key = flowy_core::track_key(track);
        if track.provider == flowy_store::LAN_PROVIDER {
            return self.lan_dl.get(&key).map_or(DL_NONE, |v| v.0);
        }
        crate::pages::downloads::row_code(self.dl.tracker.state(&key))
    }
}
