//! Arama sayfası ve hızlı aramanın ortak akışı: kullanıcının kendi şarkıları ağ beklenmeden
//! gösterilir, ağ sonucu gelince bir kez birleştirilir. Kullanıcı bu arada kaydırdıysa ya da
//! dokunduysa görünen satırlar yerinde kalır, yeniler sona eklenir. Sıralamanın kendisi burada
//! değil, `flowy_core::personalize_with_store` içindedir.

use flowy_plugin_api::{ProviderResult, SearchResults};
use flowy_store::ChoiceKind;

use super::*;

/// `SearchState.top-kind`: "En iyi sonuç" hangi bölümün ilk öğesini gösterir.
fn top_kind_id(top: TopKind) -> i32 {
    match top {
        TopKind::None | TopKind::Song => 0,
        TopKind::Artist => 1,
        TopKind::Album => 2,
        TopKind::Playlist => 3,
    }
}

/// Aynadan gelen (bilgisayardaki) şarkıların kapağı kayıtlı değildir; video kimliğinden kurulur.
fn fill_thumbnails(tracks: &mut [Track]) {
    for t in tracks.iter_mut().filter(|t| t.thumbnails.is_empty()) {
        t.thumbnails = flowy_lan::ref_thumbnails(&t.provider, &t.id);
    }
}

/// Arama işini kendi düşük öncelikli iş parçacığında çalıştırır. Depo iş parçacığından yalnız
/// geçer: önceki yazımlar (beğeni, liste) bitmiş olur, ama o iş parçacığı aramayı beklemez.
pub(super) fn on_search_thread(
    store_tx: &Sender<StoreJob>,
    job: impl FnOnce(&Store) + Send + 'static,
) {
    let _ = store_tx.send(Box::new(move |st: &Store| {
        flowy_core::on_search_thread(st, job);
    }));
}

/// Başarılı arama sonucunu kullanıcıya göre sıralar (ayar kapalıysa dokunmaz), sonra `done`
/// çağrılır. Dizin hazır değilse sonuç beklemeden önce sağlayıcının sırasıyla verilir
/// (`done(…, true)`), sıralanmışı ardından gelir. Ek sayfalar (`Join::None`) yalnız bir kez.
pub(super) fn personalized(
    store_tx: &Sender<StoreJob>,
    query: String,
    join: Join,
    res: ProviderResult<SearchResults>,
    done: impl Fn(ProviderResult<(SearchResults, TopKind)>, bool) + Send + 'static,
) {
    match res {
        Ok(mut r) => {
            let _ = store_tx.send(Box::new(move |st: &Store| {
                if join != Join::None && !flowy_core::search_ready(st, now_ms()) {
                    done(Ok((r.clone(), flowy_core::first_kind(&r))), true);
                }
                flowy_core::on_search_thread(st, move |st| {
                    let top =
                        flowy_core::personalize_with_store(st, &mut r, &query, now_ms(), join);
                    fill_thumbnails(&mut r.tracks);
                    done(Ok((r, top)), false);
                });
            }));
        }
        Err(e) => done(Err(e), false),
    }
}

/// Kullanıcının kendi şarkılarında arar (ağ yok); eşleşme yoksa da `done` çağrılır.
pub(super) fn own_results(
    store_tx: &Sender<StoreJob>,
    query: String,
    done: impl FnOnce(SearchResults) + Send + 'static,
) {
    on_search_thread(store_tx, move |st| {
        let mut r = flowy_core::library_results(st, &query, now_ms());
        fill_thumbnails(&mut r.tracks);
        done(r);
    });
}

impl PagesCtl {
    /// Arama açılınca: kitaplıkta değişen varsa ilk sorgudan önce okunur.
    pub(super) fn prepare_search(&self) {
        on_search_thread(&self.store_tx, |st| {
            flowy_core::prepare_search(st, now_ms())
        });
    }

    /// Sorguyu son aramalara yazar (gizli oturumda yazmaz).
    pub(super) fn note_recent_search(&self, q: &str) {
        if !self.remembers_choices() {
            return;
        }
        let limit = if self
            .ui()
            .is_some_and(|ui| ui.global::<crate::Phone>().get_active())
        {
            20
        } else {
            15
        };
        let q = q.to_string();
        self.store(move |st| {
            if let Err(e) = st.add_search_with_limit(&q, limit) {
                warn(format!("arama geçmişi yazılamadı: {e:#}"));
            }
        });
        self.load_recent_searches();
    }

    /// Aramanın ağ kısmı. Servis hazır değilse yeniden kurulur ve arama onu bekler.
    pub(super) fn search_fetch(&mut self, seq: u64, q: String) {
        let Some(ui) = self.ui() else { return };
        let s = ui.global::<SearchState>();
        self.search_waits_for_meta = self.meta.is_none();
        let Some(meta) = self.meta.clone() else {
            self.retry_core();
            if s.get_status() == 2 {
                s.set_more_status(3);
            } else {
                s.set_status(4);
            }
            return;
        };
        let tx = self.store_tx.clone();
        meta.clone().spawn(async move {
            let yt = meta.yt.clone();
            let q2 = q.clone();
            let res = guarded(async move { yt.search(&q2).await }).await;
            personalized(&tx, q, Join::Library, res, move |res, early| {
                post_pages(move |p| p.search_done(seq, res, early));
            });
        });
    }

    /// Müzik servisi hazır oldu: onsuz gönderilmiş arama hâlâ ekrandaysa ağdan sürdürülür
    /// (dokunulmuş listede yeni sonuçlar sona eklenir). Açık hızlı arama da.
    pub(super) fn repeat_waiting_search(&mut self) {
        if self.meta.is_none() {
            return;
        }
        let Some(ui) = self.ui() else { return };
        if std::mem::take(&mut self.search_waits_for_meta) && self.route.0 == Page::Search {
            let s = ui.global::<SearchState>();
            match s.get_status() {
                0 => {}
                2 => {
                    s.set_more_status(2);
                    self.search_failed = false;
                    self.search_fetch(self.search_gen, s.get_result_query().to_string());
                }
                _ => {
                    s.set_status(1);
                    self.search_failed = false;
                    self.search_fetch(self.search_gen, s.get_result_query().to_string());
                }
            }
        }
        if std::mem::take(&mut self.palette_waits_for_meta)
            && ui.global::<PaletteState>().get_open()
            && !self.palette_query.is_empty()
        {
            self.palette_net(self.palette_gen, self.palette_query.clone());
        }
    }

    /// Bağlantı geri geldi: yanıtsız kalan arama ("Yeniden dene" görünürken) bir kez yinelenir.
    /// İstek hâlâ yoldaysa sonucu beklenir, düşerse yinelenir. Arama aynı arama olarak sürer:
    /// dokunulmuş listede satırlar yerinde kalır, yeniler sona eklenir.
    pub(in crate::pages) fn search_network_back(&mut self) {
        let Some(ui) = self.ui() else { return };
        let s = ui.global::<SearchState>();
        let (status, more) = (s.get_status(), s.get_more_status());
        if status == 1 || (status == 2 && more == 2) {
            self.search_net_back = self.search_gen;
            return;
        }
        let q = s.get_result_query().to_string();
        // Kutudaki metin değiştiyse eski sorgu artık istenmiyor.
        if !(status == 4 || (status == 2 && (more == 3 || (more == 0 && self.search_failed))))
            || crate::pages::search::debounce_key(&s.get_text()).as_deref() != Some(q.as_str())
        {
            return;
        }
        if status == 2 && !self.search_failed {
            // Yalnız ek sayfa alınamamıştı.
            self.search_more_page();
            return;
        }
        if self.meta.is_some() {
            self.search_failed = false;
            if status == 2 {
                s.set_more_status(2);
            } else {
                s.set_status(1);
            }
        }
        self.search_fetch(self.search_gen, q);
    }

    /// `seq` aramasının isteği düştü; bağlantı istek yoldayken döndüyse bir kez yinelenir.
    pub(super) fn search_request_failed(&mut self, seq: u64) {
        if self.search_net_back == seq {
            self.search_net_back = 0;
            self.search_network_back();
        }
    }

    /// Eylemin uygulanacağı satır: `index`, orada hâlâ `key` anahtarlı şarkı varsa; yoksa o
    /// şarkının şimdiki yeri. Arama listesinde şarkı artık yoksa -1: başka satıra dokunulmaz.
    pub(super) fn keyed_row(&self, list: &str, index: i32, key: &str) -> i32 {
        let Some(rows) = self.lists.get(list).filter(|_| !key.is_empty()) else {
            return index;
        };
        let here = usize::try_from(index).ok().and_then(|i| rows.get(i));
        if here.is_some_and(|t| track_key(t) == key) {
            return index;
        }
        match rows.iter().position(|t| track_key(t) == key) {
            Some(i) => i as i32,
            None if list == "search" => -1,
            None => index,
        }
    }

    /// Paletteki karşılığı.
    pub(super) fn palette_row(&self, index: i32, key: &str) -> i32 {
        let Some(ui) = self.ui() else { return index };
        let items = ui.global::<PaletteState>().get_items();
        let here = usize::try_from(index).ok().and_then(|i| items.row_data(i));
        if key.is_empty() || here.is_some_and(|it| it.key == key) {
            return index;
        }
        items
            .iter()
            .position(|it| it.key == key)
            .map_or(-1, |i| i as i32)
    }

    /// Kendi şarkıların: sonuç gelene kadar (ve çevrimdışıyken) gösterilir.
    pub(super) fn search_own(&self, seq: u64, q: String) {
        own_results(&self.store_tx, q, move |r| {
            post_pages(move |p| p.search_own_done(seq, r));
        });
    }

    fn search_own_done(&mut self, seq: u64, r: SearchResults) {
        if seq != self.search_gen || self.search_shown == seq || r.tracks.is_empty() {
            return;
        }
        // Bağlantıyla açılan şarkı zaten ilk satırda duruyor.
        if self
            .pinned_search_track
            .as_ref()
            .is_some_and(|(pin_seq, _)| *pin_seq == seq)
        {
            return;
        }
        let Some(ui) = self.ui() else { return };
        let waiting = ui.global::<SearchState>().get_status() == 1;
        self.show_search_results(r, TopKind::Song, false);
        self.search_own_shown = seq;
        // Liste sonunda "aranıyor" ya da (ağ yoksa) "yeniden dene" durur.
        ui.global::<SearchState>()
            .set_more_status(if waiting { 2 } else { 3 });
        self.search_failed = !waiting;
    }

    /// `early`: dizin hazır değildi, sıra sağlayıcının; sıralanmış sonuç ardından gelir.
    pub(super) fn search_done(
        &mut self,
        seq: u64,
        res: ProviderResult<(SearchResults, TopKind)>,
        early: bool,
    ) {
        if seq != self.search_gen {
            return;
        }
        let pinned = self
            .pinned_search_track
            .as_ref()
            .is_some_and(|(pin_seq, _)| *pin_seq == seq);
        // Ekranda zaten bir şey varken ara sıra gösterilmez: tek birleşme olur.
        if early && (pinned || self.search_own_shown == seq) {
            return;
        }
        let Some(ui) = self.ui() else { return };
        let s = ui.global::<SearchState>();
        let own_shown = self.search_own_shown == seq;
        // Ağ yokken yerel dosyaların açılmıştı: geç gelen sonuç o listeden çıkarmaz.
        let on_local = s.get_status() == 2 && s.get_tab() == super::local_ctl::LOCAL_TAB;
        match res {
            Ok((mut r, top)) => {
                self.search_shown = seq;
                self.search_net_back = 0;
                self.search_failed = false;
                let pinned = self
                    .pinned_search_track
                    .take_if(|(pin_seq, _)| *pin_seq == seq)
                    .map(|(_, t)| t);
                let focus_first = pinned.is_some();
                if let Some(pin) = pinned {
                    pin_first(&mut r.tracks, pin);
                }
                if early {
                    self.search_early_shown = seq;
                }
                let shown = own_shown || (self.search_early_shown == seq && !early);
                if shown && s.get_touched() {
                    self.append_search_results(r);
                } else {
                    self.show_search_results(r, top, focus_first);
                    if on_local && s.get_local_count() > 0 {
                        s.set_tab(super::local_ctl::LOCAL_TAB);
                    }
                }
            }
            Err(e) => {
                warn(format!("arama başarısız: {e}"));
                self.search_failed = true;
                if own_shown {
                    s.set_more_status(3);
                } else if self
                    .pinned_search_track
                    .as_ref()
                    .is_some_and(|(pin_seq, _)| *pin_seq == seq)
                {
                    // Bağlantıdaki şarkı zaten gösteriliyor: arama hatası onu silmez.
                    s.set_status(2);
                    s.set_more_status(0);
                } else {
                    s.set_status(4);
                }
                self.adopt_local_results();
                self.search_request_failed(seq);
            }
        }
    }

    /// Kullanıcı kendi şarkılarında gezinirken ağ sonucu geldi: satırlar ve açık sekme yerinde
    /// kalır, yeni şarkılar sona eklenir.
    fn append_search_results(&mut self, r: SearchResults) {
        let Some(ui) = self.ui() else { return };
        self.append_search_tracks(r.tracks);
        let s = ui.global::<SearchState>();
        let songs = s.get_tracks().row_count();
        s.set_tab_counts(vec_model(
            [songs, r.artists.len(), r.albums.len(), r.playlists.len()]
                .iter()
                .map(|&n| n as i32)
                .collect(),
        ));
        s.set_artists(vec_model(
            r.artists.iter().map(crate::pages::artist_card).collect(),
        ));
        s.set_albums(vec_model(
            r.albums.iter().map(crate::pages::album_card).collect(),
        ));
        s.set_playlists(vec_model(
            r.playlists
                .iter()
                .map(crate::pages::playlist_card)
                .collect(),
        ));
        if self.search_early_shown != self.search_gen {
            self.search_more_pages = 0;
        }
        s.set_more_status(1);
    }

    /// Şarkıları açık listenin sonuna ekler (gösterilenler ve aynı şarkının başka kimliği
    /// atlanır). Liste büyüdüyse `true`.
    pub(super) fn append_search_tracks(&mut self, fresh: Vec<Track>) -> bool {
        let Some(ui) = self.ui() else { return false };
        let s = ui.global::<SearchState>();
        let mut tracks = self.lists.get("search").cloned().unwrap_or_default();
        let before = tracks.len();
        if s.get_status() != 2 {
            return false;
        }
        if ui.global::<SettingsState>().get_search_personalize() {
            tracks.extend(flowy_store::new_songs(&tracks, fresh));
        } else {
            // Ayar kapalı: 0.5.4'teki gibi yalnız aynı kimlik atlanır.
            let mut seen: HashSet<String> = tracks.iter().map(track_key).collect();
            tracks.extend(fresh.into_iter().filter(|t| seen.insert(track_key(t))));
        }
        if tracks.len() == before {
            return false;
        }
        let all = SearchResults {
            tracks,
            albums: vec![],
            artists: vec![],
            playlists: vec![],
        };
        let mut rows = search_tabs(&all, |t| self.is_hearted(&track_key(t))).tracks;
        self.decorate_rows(&mut rows);
        self.mark_unavailable(&mut rows, &all.tracks);
        let mut counts: Vec<i32> = s.get_tab_counts().iter().collect();
        if let Some(first) = counts.first_mut() {
            *first = all.tracks.len() as i32;
        }
        s.set_tab_counts(vec_model(counts));
        if rows.iter().any(|t| !t.album.is_empty()) {
            s.set_has_album(true);
        }
        self.lists.insert("search", all.tracks);
        // Var olan modele ekle: liste baştan kurulmaz, kaydırma konumu korunur.
        let model = s.get_tracks();
        match model.as_any().downcast_ref::<VecModel<TrackRow>>() {
            Some(vm) if vm.row_count() == before => {
                for r in rows.into_iter().skip(before) {
                    vm.push(r);
                }
            }
            _ => s.set_tracks(vec_model(rows)),
        }
        true
    }

    /// Arama satırına dokunuldu: ağ sonucu gelince satırlar artık yer değiştirmez.
    pub(super) fn note_search_touch(&self, list: &str) {
        if list == "search"
            && let Some(ui) = self.ui()
        {
            ui.global::<SearchState>().set_touched(true);
        }
    }

    pub(super) fn set_search_top(&self, s: &SearchState<'_>, top: TopKind) {
        s.set_top_kind(top_kind_id(top));
    }

    // --- Seçimden öğrenme (yalnız bu cihazda; gizli oturumda hiç) ---

    fn remembers_choices(&self) -> bool {
        !self.counter_private
            && self
                .ui()
                .is_some_and(|ui| !ui.global::<SettingsState>().get_private_session())
    }

    /// Bu sorguda bu şarkı çalındı.
    pub(super) fn remember_song(&self, query: &str, track: &Track) {
        if query.is_empty() || !self.remembers_choices() {
            return;
        }
        let (query, track) = (query.to_string(), track.clone());
        self.store(move |st| {
            if let Err(e) = flowy_core::remember_song(st, &query, &track) {
                warn(format!("arama seçimi yazılamadı: {e}"));
            }
        });
    }

    /// Bu sorguda bu sanatçı, albüm ya da liste açıldı.
    pub(super) fn remember_opened(&self, query: &str, page: Page, id: &str) {
        let kind = match page {
            Page::Artist => ChoiceKind::Artist,
            Page::Album => ChoiceKind::Album,
            Page::Playlist => ChoiceKind::Playlist,
            _ => return,
        };
        if query.is_empty() || !self.remembers_choices() {
            return;
        }
        let (query, id) = (query.to_string(), id.to_string());
        self.store(move |st| {
            if let Err(e) = flowy_core::remember_opened(st, &query, kind, &id) {
                warn(format!("arama seçimi yazılamadı: {e}"));
            }
        });
    }

    /// Aramadan açılan sanatçı, albüm ve liste kapağıyla son aramalarda durur.
    pub(super) fn note_opened_search(&self, query: &str, card: &CardItem) {
        if query.is_empty()
            || !self.remembers_choices()
            || !matches!(card.kind.as_str(), "artist" | "album" | "playlist")
        {
            return;
        }
        let item = flowy_store::OpenedSearch {
            kind: card.kind.to_string(),
            id: card.id.to_string(),
            title: card.title.to_string(),
            subtitle: card.subtitle.to_string(),
            art_url: card.art_url.to_string(),
        };
        self.store(move |st| {
            if let Err(e) = st.add_opened_search(item) {
                warn(format!("arama geçmişi yazılamadı: {e:#}"));
            }
        });
    }

    /// Arama sonuçları ekrandaysa sorgu (yoksa boş).
    pub(super) fn shown_search_query(&self) -> String {
        match self.ui() {
            Some(ui) if self.route.0 == Page::Search => {
                let s = ui.global::<SearchState>();
                if s.get_status() == 2 {
                    s.get_result_query().to_string()
                } else {
                    String::new()
                }
            }
            _ => String::new(),
        }
    }

    // --- Hızlı arama paleti ---

    pub(super) fn palette_fetch(&mut self, seq: u64, key: String) {
        if seq != self.palette_gen {
            return;
        }
        self.palette_query = key.clone();
        let online = self.meta.is_some();
        own_results(&self.store_tx, key.clone(), move |r| {
            post_pages(move |p| {
                if seq != p.palette_gen {
                    return;
                }
                if r.tracks.is_empty() {
                    if !online {
                        p.palette_failed();
                    }
                    return;
                }
                p.palette_show_results(&r, TopKind::Song);
            })
        });
        self.palette_net(seq, key);
    }

    /// Hızlı aramanın ağ kısmı.
    fn palette_net(&mut self, seq: u64, key: String) {
        self.palette_waits_for_meta = self.meta.is_none();
        let Some(meta) = self.meta.clone() else {
            // Müzik servisi hazır değil (çevrimdışı ya da başlatılamadı): kendi şarkıların
            // gösterilir, eşleşme yoksa hata durumu görünür. Başlatma başarısızsa yeniden denenir;
            // hazır olunca açık arama sürer.
            self.retry_core();
            return;
        };
        let tx = self.store_tx.clone();
        meta.clone().spawn(async move {
            let yt = meta.yt.clone();
            let q2 = key.clone();
            let res = guarded(async move { yt.search(&q2).await }).await;
            personalized(&tx, key, Join::Library, res, move |res, early| {
                post_pages(move |p| {
                    // Listede zaten satır varken ara sıra gösterilmez.
                    let shown = p
                        .ui()
                        .is_some_and(|ui| ui.global::<PaletteState>().get_status() == 2);
                    if seq != p.palette_gen || (early && shown) {
                        return;
                    }
                    match res {
                        Ok((r, top)) => p.palette_show_results(&r, top),
                        Err(e) => {
                            warn(format!("hızlı arama başarısız: {e}"));
                            p.palette_failed();
                        }
                    }
                })
            });
        });
    }

    /// Ağ yanıt vermedi: kendi şarkıların listeleniyorsa onlar kalır.
    fn palette_failed(&mut self) {
        let Some(ui) = self.ui() else { return };
        let ps = ui.global::<PaletteState>();
        if ps.get_status() == 2 {
            return;
        }
        ps.set_items(vec_model(Vec::new()));
        ps.set_selected(-1);
        ps.set_status(4);
        self.palette_targets.clear();
    }

    fn palette_show_results(&mut self, r: &SearchResults, top: TopKind) {
        let Some(ui) = self.ui() else { return };
        let ps = ui.global::<PaletteState>();
        let mut items = palette_items_for(r, top);
        // Kendi şarkıların arasında seçim yapılmaya başlandı: satırlar yerinde kalır.
        if ps.get_status() == 2 && ps.get_touched() {
            let shown: Vec<Track> = self
                .palette_targets
                .iter()
                .filter_map(|t| match t {
                    PaletteTarget::Play(t) => Some(t.clone()),
                    _ => None,
                })
                .collect();
            let fresh: HashSet<String> = flowy_store::new_songs(&shown, r.tracks.clone())
                .iter()
                .map(track_key)
                .collect();
            let room = PALETTE_TRACKS.saturating_sub(shown.len());
            let mut added = 0;
            items = palette_items_for(r, TopKind::Song);
            items.retain(|(_, t)| match t {
                PaletteTarget::Play(t) => {
                    let keep = fresh.contains(&track_key(t)) && added < room;
                    added += usize::from(keep);
                    keep
                }
                _ => true,
            });
            // Var olan modele eklenir: liste baştan kurulmaz, kaydırma konumu korunur.
            let model = ps.get_items();
            let (rows, targets): (Vec<_>, Vec<_>) = items.into_iter().unzip();
            match model.as_any().downcast_ref::<VecModel<PaletteItem>>() {
                Some(vm) => vm.extend(rows),
                None => ps.set_items(vec_model(model.iter().chain(rows).collect())),
            }
            self.palette_targets.extend(targets);
            return;
        }
        ps.set_status(if items.is_empty() { 3 } else { 2 });
        ps.set_selected(if items.is_empty() { -1 } else { 0 });
        let (rows, targets): (Vec<_>, Vec<_>) = items.into_iter().unzip();
        self.palette_targets = targets;
        ps.set_items(vec_model(rows));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flowy_plugin_api::{ArtistRef, ArtistSummary, ErrorKind, ProviderError};

    fn track(id: &str, title: &str, artist: &str) -> Track {
        Track {
            provider: "ytmusic".into(),
            id: id.into(),
            title: title.into(),
            artists: vec![ArtistRef {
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

    fn results(tracks: &[(&str, &str, &str)]) -> SearchResults {
        SearchResults {
            tracks: tracks.iter().map(|(i, t, a)| track(i, t, a)).collect(),
            albums: vec![],
            artists: vec![ArtistSummary {
                provider: "ytmusic".into(),
                id: "UC1".into(),
                name: "Lodos".into(),
                thumbnails: vec![],
            }],
            playlists: vec![],
        }
    }

    fn ids(p: &PagesCtl) -> Vec<&str> {
        p.lists["search"].iter().map(|t| t.id.as_str()).collect()
    }

    fn titles(ui: &AppWindow) -> Vec<String> {
        ui.global::<SearchState>()
            .get_tracks()
            .iter()
            .map(|r| r.title.to_string())
            .collect()
    }

    /// Bağlantı dönünce yanıtsız kalan arama kendiliğinden bir kez yinelenir. Servis yok; her
    /// ağ isteği servisi yeniden kurma denemesi (`tried`) olarak sayılır.
    fn network_return_repeats_a_failed_search_once(
        p: &mut PagesCtl,
        ui: &AppWindow,
        tried: &std::cell::Cell<i32>,
        start: &dyn Fn(&mut PagesCtl) -> u64,
    ) {
        let s = ui.global::<SearchState>();
        let failed = || Err(ProviderError::new(ErrorKind::Network, "yok"));
        // Bağlantı bir kez döner; kaç istek gönderildiğini verir.
        let back = |p: &mut PagesCtl| {
            p.meta_failed = true;
            let before = tried.get();
            p.search_network_back();
            tried.get() - before
        };
        // Kullanıcı satıra basmış: aynı arama sürer, satırlar yerinde kalır.
        let seq = start(p);
        p.note_search_touch("search");
        p.search_done(seq, failed(), false);
        assert_eq!((s.get_status(), s.get_more_status()), (2, 3));
        assert_eq!(back(p), 1);
        assert_eq!(p.search_gen, seq, "yeni arama başlamaz");
        assert!(s.get_touched());
        assert_eq!(ids(p), ["own1", "own2"]);
        let net = results(&[("n1", "Lodos", "Yabancı"), ("own1", "Lodos", "Mira")]);
        p.search_done(seq, Ok((net, TopKind::Song)), false);
        assert_eq!(ids(p), ["own1", "own2", "n1"]);
        assert_eq!((s.get_status(), s.get_more_status()), (2, 1));
        // Yanıt gelmişse bağlantı değişse de aranmaz.
        assert_eq!(back(p), 0);

        // İstek yoldayken bağlantı döndü: beklenir; o istek düşerse bir kez yinelenir.
        let seq = start(p);
        assert_eq!(back(p), 0);
        let before = tried.get();
        p.search_done(seq, failed(), false);
        assert_eq!(tried.get() - before, 1);
        p.meta_failed = true;
        p.search_done(seq, failed(), false);
        assert_eq!(tried.get() - before, 1, "döngüye girmez");

        // Sorgu değişti: eskisi için dönen bağlantı da, düşen istek de yenisini tetiklemez.
        let old = start(p);
        assert_eq!(back(p), 0);
        let seq = start(p);
        p.meta_failed = true;
        let before = tried.get();
        p.search_done(old, failed(), false);
        p.search_done(seq, failed(), false);
        assert_eq!(tried.get() - before, 0);
        // Kutudaki metin değişmişse eski sorgu çalışmaz.
        s.set_text("poyraz".into());
        assert_eq!(back(p), 0);
        s.set_text("lodos".into());
        assert_eq!(back(p), 1);

        // Hiç sonuç yokken (yalnız hata ekranı) de sürer.
        p.search_submit("lodos".into());
        s.set_status(1);
        p.search_done(p.search_gen, failed(), false);
        assert_eq!(s.get_status(), 4);
        assert_eq!(back(p), 1);
        // Yalnız yerel dosyalar eşleşti: liste sonunda yeniden denenebilir, bağlantı dönünce de
        // sürer; gelen sonuç kullanıcıyı açık listeden çıkarmaz.
        let local_tab = super::super::local_ctl::LOCAL_TAB;
        p.search_submit("lodos".into());
        s.set_local_count(1);
        s.set_status(1);
        let seq = p.search_gen;
        p.search_done(seq, failed(), false);
        assert_eq!((s.get_status(), s.get_more_status()), (2, 3));
        assert_eq!(s.get_tab(), local_tab);
        assert!(p.search_failed);
        assert_eq!(back(p), 1);
        s.set_more_status(0);
        assert_eq!(back(p), 1);
        let net = results(&[("n1", "Lodos", "Yabancı")]);
        p.search_done(seq, Ok((net, TopKind::Song)), false);
        assert_eq!((ids(p), s.get_tab()), (vec!["n1"], local_tab));
        assert_eq!((s.get_more_status(), back(p)), (1, 0));
        // Servis hiç yokken yerel sonuç sonradan geldi.
        p.search_submit("lodos".into());
        assert_eq!(s.get_status(), 4);
        s.set_local_count(1);
        p.adopt_local_results();
        assert_eq!((s.get_status(), s.get_more_status()), (2, 3));
        assert!(p.search_failed);
        s.set_local_count(0);
        s.set_tab(0);
        // Düşen "daha fazla" isteği de.
        let seq = start(p);
        p.search_shown = seq;
        p.search_more_done(seq, 1, failed());
        assert_eq!((s.get_status(), s.get_more_status()), (2, 3));
        assert!(!p.search_failed);
        assert_eq!(back(p), 1);
        // Arama kapatıldı.
        s.set_status(0);
        assert_eq!(back(p), 0);
        // Sonraki sınamalar için temiz arama.
        start(p);
    }

    /// Tek test: başsız pencere sınaması süreç başına bir kez kurulabilir.
    #[test]
    fn own_songs_show_first_and_rows_stay_put_after_a_touch() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = AppWindow::new().unwrap();
        let (tx, rx) = crossbeam_channel::unbounded::<StoreJob>();
        let mut p = PagesCtl::new(ui.as_weak(), tx, PathBuf::new(), 0);
        let s = ui.global::<SearchState>();
        let own = || results(&[("own1", "Lodos", "Mira"), ("own2", "Lodos Vakti", "Umay")]);
        let net = || {
            results(&[
                ("own1", "Lodos", "Mira"),
                ("n1", "Lodos", "Yabancı"),
                ("n2", "Lodos", "Umay"),
                ("own2", "Lodos Vakti", "Umay"),
            ])
        };
        // Ağ beklenirken kendi şarkıların listelenir.
        let start = |p: &mut PagesCtl| {
            p.search_submit("lodos".into());
            assert!(!s.get_touched());
            s.set_status(1);
            let seq = p.search_gen;
            p.search_own_done(seq, own());
            assert_eq!((s.get_status(), s.get_more_status()), (2, 2));
            seq
        };

        let seq = start(&mut p);
        assert_eq!(ids(&p), ["own1", "own2"]);
        // Dokunulmadı: ağ sonucuyla bir kez birleşir.
        p.search_done(seq, Ok((net(), TopKind::Artist)), false);
        assert_eq!(ids(&p), ["own1", "n1", "n2", "own2"]);
        assert_eq!((s.get_top_kind(), s.get_more_status()), (1, 1));
        // Geç kalan kendi sonucu artık listeyi değiştirmez.
        p.search_own_done(seq, own());
        assert_eq!(ids(&p).len(), 4);

        // Kaydırıldı ya da dokunuldu: satırlar yerinde kalır, yeniler sona eklenir.
        let seq = start(&mut p);
        p.note_search_touch("detail");
        assert!(!s.get_touched());
        p.note_search_touch("search");
        p.search_done(seq, Ok((net(), TopKind::Artist)), false);
        assert_eq!(ids(&p), ["own1", "own2", "n1", "n2"]);
        assert_eq!(titles(&ui), ["Lodos", "Lodos Vakti", "Lodos", "Lodos"]);
        assert_eq!((s.get_top_kind(), s.get_more_status()), (0, 1));
        assert_eq!(s.get_tab_counts().iter().collect::<Vec<_>>(), [4, 1, 0, 0]);

        // Ağ yok: kendi şarkıların kalır, liste sonunda yeniden denenebilir.
        let seq = start(&mut p);
        let err = || ProviderError::new(ErrorKind::Network, "yok");
        p.search_done(seq, Err(err()), false);
        assert_eq!((s.get_status(), s.get_more_status()), (2, 3));
        assert_eq!(ids(&p), ["own1", "own2"]);
        p.search_more();
        assert!(p.search_gen > seq, "yeniden deneme aramayı baştan başlatır");
        // Servis hiç yokken de (çevrimdışı açılış) sonradan gelen kendi şarkıların görünür.
        assert_eq!(s.get_status(), 4);
        let seq = p.search_gen;
        p.search_own_done(seq, own());
        assert_eq!((s.get_status(), s.get_more_status()), (2, 3));
        // Eski aramanın sonucu yeni aramaya yazılmaz.
        p.search_done(seq - 1, Ok((net(), TopKind::Song)), false);
        assert_eq!(ids(&p), ["own1", "own2"]);

        // Servis yokken gönderilen arama, servis hazır olunca yinelenir.
        p.route = (Page::Search, String::new());
        p.search_submit("lodos".into());
        assert!(p.search_waits_for_meta);
        p.repeat_waiting_search();
        assert!(p.search_waits_for_meta, "servis gelene kadar bekler");

        // Eylem anahtarı taşıyan satırındır; önceki basışlar hiçbir şeyi değiştirmez.
        assert_eq!(p.keyed_row("search", 1, "ytmusic:own2"), 1);
        assert_eq!(p.keyed_row("search", 0, "ytmusic:own2"), 1, "satır kaymış");
        assert_eq!(p.keyed_row("search", 0, "ytmusic:yok"), -1);
        assert_eq!(p.keyed_row("search", 1, ""), 1);
        assert_eq!(p.keyed_row("detail", 3, "ytmusic:own1"), 3);

        // Dizin hazır değil: ağ sonucu beklemeden sağlayıcının sırasıyla görünür, sonra bir kez
        // sıralanır; bu arada dokunulduysa satırlar yerinde kalır, sekme de kullanıcınındır.
        for touched in [false, true] {
            p.search_submit("lodos".into());
            s.set_status(1);
            let seq = p.search_gen;
            let raw = || results(&[("n1", "Lodos", "Yabancı"), ("own1", "Lodos", "Mira")]);
            p.search_done(seq, Ok((raw(), TopKind::Song)), true);
            assert_eq!(ids(&p), ["n1", "own1"]);
            assert_eq!(s.get_status(), 2);
            // Kendi şarkıların geç gelirse listeyi değiştirmez.
            p.search_own_done(seq, own());
            assert_eq!(ids(&p), ["n1", "own1"]);
            s.set_tab(1);
            s.set_touched(touched);
            p.search_done(seq, Ok((net(), TopKind::Artist)), false);
            let want: &[&str] = if touched {
                &["n1", "own1", "n2", "own2"]
            } else {
                &["own1", "n1", "n2", "own2"]
            };
            assert_eq!(ids(&p), want);
            assert_eq!(s.get_tab(), 1);
        }
        // Kendi şarkıların ekrandayken ara sıra gösterilmez.
        let seq = start(&mut p);
        p.search_done(seq, Ok((net(), TopKind::Song)), true);
        assert_eq!(ids(&p), ["own1", "own2"]);

        // Ayar kapalıyken ek sayfalar yalnız kimliğe göre süzülür (0.5.4).
        let shown = p.lists["search"].len();
        let again = || vec![track("baska-kimlik", "Lodos", "Mira")];
        p.append_search_tracks(again());
        assert_eq!(p.lists["search"].len(), shown);
        ui.global::<SettingsState>().set_search_personalize(false);
        p.append_search_tracks(again());
        assert_eq!(p.lists["search"].len(), shown + 1);
        ui.global::<SettingsState>().set_search_personalize(true);

        // Servis sonradan düştüyse "Daha fazla" da onu yeniden kurdurur; dokunulmuş arama da
        // servis hazır olunca sürer.
        let tried = Rc::new(std::cell::Cell::new(0));
        let count = Rc::clone(&tried);
        p.set_core_retry(Rc::new(move || count.set(count.get() + 1)));
        p.meta_failed = true;
        s.set_status(2);
        s.set_more_status(1);
        p.search_failed = false;
        p.search_waits_for_meta = false;
        p.search_more();
        assert_eq!(tried.get(), 1);
        assert!(p.search_waits_for_meta);
        s.set_touched(true);
        p.repeat_waiting_search();
        assert!(p.search_waits_for_meta, "servis hâlâ yok: arama beklemede");

        network_return_repeats_a_failed_search_once(&mut p, &ui, &tried, &start);

        // Gizli oturumda sorgu son aramalara yazılmaz.
        while rx.try_recv().is_ok() {}
        let store = Store::open_in_memory().unwrap();
        let run = |rx: &crossbeam_channel::Receiver<StoreJob>| {
            while let Ok(job) = rx.try_recv() {
                job(&store);
            }
        };
        ui.global::<SettingsState>().set_private_session(true);
        p.note_recent_search("gizli sorgu");
        run(&rx);
        assert!(store.recent_searches().unwrap().is_empty());
        ui.global::<SettingsState>().set_private_session(false);
        p.note_recent_search("lodos");
        run(&rx);
        assert_eq!(store.recent_searches().unwrap(), ["lodos"]);
        s.set_status(1);
        let seq = p.search_gen;
        p.search_own_done(seq, own());

        // Hızlı arama: aynı kural.
        let ps = ui.global::<PaletteState>();
        let songs = |p: &PagesCtl| -> Vec<String> {
            p.palette_targets
                .iter()
                .map(|t| match t {
                    PaletteTarget::Play(t) => t.id.clone(),
                    PaletteTarget::Open(_, id) => id.clone(),
                    PaletteTarget::Import(_) => String::new(),
                })
                .collect()
        };
        let only_songs = SearchResults {
            artists: vec![],
            ..own()
        };
        ps.set_status(1);
        p.palette_show_results(&only_songs, TopKind::Song);
        p.palette_show_results(&net(), TopKind::Artist);
        assert_eq!(songs(&p), ["UC1", "own1", "n1", "n2", "own2"]);
        ps.set_status(1);
        p.palette_show_results(&only_songs, TopKind::Song);
        p.palette_move(1);
        p.palette_show_results(&net(), TopKind::Artist);
        assert_eq!(songs(&p), ["own1", "own2", "n1", "n2", "UC1"]);
        assert_eq!(ps.get_selected(), 1);
        // Satır anahtarıyla bulunur, sırası ne olursa olsun; artık yoksa hiçbir şey açılmaz.
        assert_eq!(p.palette_row(0, "song:ytmusic:n1"), 2);
        assert_eq!(p.palette_row(1, "song:ytmusic:own2"), 1);
        assert_eq!(p.palette_row(1, "song:ytmusic:yok"), -1);
        assert_eq!(p.palette_row(1, ""), 1);
        // İlk satıra basmak da (seçim 0 kalsa bile) sırayı dondurur, model yerinde büyür.
        ps.set_status(1);
        ps.set_touched(false);
        p.palette_show_results(&only_songs, TopKind::Song);
        let model = ps.get_items();
        ps.set_touched(true);
        p.palette_show_results(&net(), TopKind::Artist);
        assert_eq!(songs(&p), ["own1", "own2", "n1", "n2", "UC1"]);
        assert_eq!(model.row_count(), 5, "aynı model");
        p.palette_failed();
        assert_eq!(ps.get_status(), 2);

        // Seçim: hatırlanır, gizli oturumda hatırlanmaz.
        while rx.try_recv().is_ok() {}
        let store = Store::open_in_memory().unwrap();
        ui.global::<SettingsState>().set_private_session(true);
        p.remember_song("lodos", &track("n1", "Lodos", "Yabancı"));
        p.remember_opened("lodos", Page::Artist, "UC1");
        assert!(rx.try_recv().is_err());
        // Çekirdeğin geç yanıtı anahtarı geri çevirse de istenen durum geçerlidir.
        ui.global::<SettingsState>().set_private_session(false);
        p.counter_private = true;
        p.remember_song("lodos", &track("n1", "Lodos", "Yabancı"));
        assert!(rx.try_recv().is_err());
        p.counter_private = false;
        p.remember_song("lodos", &track("n1", "Lodos", "Yabancı"));
        p.remember_opened("lodos", Page::Artist, "UC1");
        while let Ok(job) = rx.try_recv() {
            job(&store);
        }
        assert_eq!(store.search_choices("Lodos").unwrap().len(), 2);
    }
}
