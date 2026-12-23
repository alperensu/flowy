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
fn on_search_thread(store_tx: &Sender<StoreJob>, job: impl FnOnce(&Store) + Send + 'static) {
    let _ = store_tx.send(Box::new(move |st: &Store| {
        flowy_core::on_search_thread(st, job);
    }));
}

/// Başarılı arama sonucunu kullanıcıya göre sıralar (ayar kapalıysa dokunmaz), sonra `done`
/// çağrılır.
pub(super) fn personalized(
    store_tx: &Sender<StoreJob>,
    query: String,
    join: Join,
    res: ProviderResult<SearchResults>,
    done: impl FnOnce(ProviderResult<(SearchResults, TopKind)>) + Send + 'static,
) {
    match res {
        Ok(mut r) => {
            on_search_thread(store_tx, move |st| {
                let top = flowy_core::personalize_with_store(st, &mut r, &query, now_ms(), join);
                fill_thumbnails(&mut r.tracks);
                done(Ok((r, top)));
            });
        }
        Err(e) => done(Err(e)),
    }
}

/// Kullanıcının kendi şarkılarında arar (ağ yok); eşleşme yoksa da `done` çağrılır.
fn own_results(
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

    /// Müzik servisi hazır oldu: onsuz gönderilmiş arama hâlâ ekrandaysa yinelenir.
    pub(super) fn repeat_waiting_search(&mut self) {
        if !std::mem::take(&mut self.search_waits_for_meta) || self.route.0 != Page::Search {
            return;
        }
        let Some(ui) = self.ui() else { return };
        let s = ui.global::<SearchState>();
        if s.get_status() != 0 && !s.get_touched() {
            self.search_submit(s.get_result_query());
        }
    }

    /// Eylemin uygulanacağı satır: arama listesinde basılan şarkının şimdiki yeri (`index`
    /// basıldıktan sonra kaymış olabilir), öteki listelerde `index`.
    pub(super) fn pressed_row(&self, list: &str, index: i32) -> i32 {
        if list != "search" {
            return index;
        }
        let key = self
            .ui()
            .map(|ui| ui.global::<SearchState>().get_pressed_key())
            .unwrap_or_default();
        self.lists
            .get(list)
            .filter(|_| !key.is_empty())
            .and_then(|rows| rows.iter().position(|t| track_key(t) == key.as_str()))
            .map_or(index, |i| i as i32)
    }

    /// Paletteki karşılığı: basılan satırın şimdiki yeri, klavyede `index`.
    pub(super) fn pressed_palette_row(&self, index: i32) -> i32 {
        let Some(ui) = self.ui() else { return index };
        let ps = ui.global::<PaletteState>();
        let key = ps.get_pressed_key();
        if key.is_empty() {
            return index;
        }
        ps.get_items()
            .iter()
            .position(|it| it.key == key)
            .map_or(index, |i| i as i32)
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

    pub(super) fn search_done(&mut self, seq: u64, res: ProviderResult<(SearchResults, TopKind)>) {
        if seq != self.search_gen {
            return;
        }
        let Some(ui) = self.ui() else { return };
        let s = ui.global::<SearchState>();
        let own_shown = self.search_own_shown == seq;
        match res {
            Ok((mut r, top)) => {
                self.search_shown = seq;
                let pinned = self
                    .pinned_search_track
                    .take_if(|(pin_seq, _)| *pin_seq == seq)
                    .map(|(_, t)| t);
                let focus_first = pinned.is_some();
                if let Some(pin) = pinned {
                    pin_first(&mut r.tracks, pin);
                }
                if own_shown && s.get_touched() {
                    self.append_search_results(r);
                } else {
                    self.show_search_results(r, top, focus_first);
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
        self.search_more_pages = 0;
        s.set_more_status(1);
    }

    /// Şarkıları açık listenin sonuna ekler (gösterilenler ve aynı şarkının başka kimliği
    /// atlanır). Liste büyüdüyse `true`.
    pub(super) fn append_search_tracks(&mut self, fresh: Vec<Track>) -> bool {
        let Some(ui) = self.ui() else { return false };
        let s = ui.global::<SearchState>();
        let mut tracks = self.lists.get("search").cloned().unwrap_or_default();
        let before = tracks.len();
        let fresh = flowy_store::new_songs(&tracks, fresh);
        tracks.extend(fresh);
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
        let meta = self.meta.clone();
        let online = meta.is_some();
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
        let Some(meta) = meta else {
            // Müzik servisi hazır değil (çevrimdışı ya da başlatılamadı): kendi şarkıların
            // gösterilir, eşleşme yoksa hata durumu görünür; başlatma başarısızsa yeniden denenir.
            self.retry_core();
            return;
        };
        let tx = self.store_tx.clone();
        meta.clone().spawn(async move {
            let yt = meta.yt.clone();
            let q2 = key.clone();
            let res = guarded(async move { yt.search(&q2).await }).await;
            personalized(&tx, key, Join::Library, res, move |res| {
                post_pages(move |p| {
                    if seq != p.palette_gen {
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
        p.search_done(seq, Ok((net(), TopKind::Artist)));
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
        p.search_done(seq, Ok((net(), TopKind::Artist)));
        assert_eq!(ids(&p), ["own1", "own2", "n1", "n2"]);
        assert_eq!(titles(&ui), ["Lodos", "Lodos Vakti", "Lodos", "Lodos"]);
        assert_eq!((s.get_top_kind(), s.get_more_status()), (0, 1));
        assert_eq!(s.get_tab_counts().iter().collect::<Vec<_>>(), [4, 1, 0, 0]);

        // Ağ yok: kendi şarkıların kalır, liste sonunda yeniden denenebilir.
        let seq = start(&mut p);
        let err = || ProviderError::new(ErrorKind::Network, "yok");
        p.search_done(seq, Err(err()));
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
        p.search_done(seq - 1, Ok((net(), TopKind::Song)));
        assert_eq!(ids(&p), ["own1", "own2"]);

        // Eylem basılan şarkınındır, sırası değişmiş olsa da.
        s.set_pressed_key("ytmusic:own2".into());
        assert_eq!(p.pressed_row("search", 0), 1);
        assert_eq!(p.pressed_row("detail", 0), 0);
        s.set_pressed_key("ytmusic:artik-yok".into());
        assert_eq!(p.pressed_row("search", 0), 0);

        // Servis yokken gönderilen arama, servis hazır olunca yinelenir.
        p.route = (Page::Search, String::new());
        p.search_submit("lodos".into());
        assert!(p.search_waits_for_meta);
        let seq = p.search_gen;
        p.repeat_waiting_search();
        assert!(p.search_gen > seq);

        // Y3-ESKI: 1. satıra basıldıktan sonra 2. satırın sanatçı adına sağ tıklandı.
        s.set_pressed_key("ytmusic:own1".into());
        let stale_row = p.pressed_row("search", 1);
        s.set_pressed_key("".into());
        assert_eq!(stale_row, 1, "eylem başka satıra gitti");
        // Y3-ESKI-SON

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

        // Gizli oturumda sorgu son aramalara yazılmaz.
        while rx.try_recv().is_ok() {}
        let store = Store::open_in_memory().unwrap();
        let run = |rx: &crossbeam_channel::Receiver<StoreJob>| {
            while let Ok(job) = rx.try_recv() {
                job(&store);
            }
        };
        ui.global::<SettingsState>().set_private_session(true);
        p.search_submit("gizli sorgu".into());
        run(&rx);
        assert!(store.recent_searches().unwrap().is_empty());
        ui.global::<SettingsState>().set_private_session(false);
        p.search_submit("lodos".into());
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
        // Basılan satır anahtarıyla bulunur, sırası ne olursa olsun; klavye sırayı kullanır.
        ps.set_pressed_key("song:ytmusic:n1".into());
        assert_eq!(p.pressed_palette_row(0), 2);
        ps.set_pressed_key("".into());
        assert_eq!(p.pressed_palette_row(1), 1);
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
