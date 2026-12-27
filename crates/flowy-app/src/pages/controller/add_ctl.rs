//! Telefon liste sayfasının "Ekle" sayfası ve düzenleme kipi.
//!
//! Ekle: arama (hızlı aramayla aynı yol) ya da öneriler (son çalınanlar, beğenilenler);
//! satırdaki düğme şarkıyı doğrudan AÇIK listeye ekler, işaretliyse çıkarır. Yerel listede
//! `Store`, bilgisayardaki listede kalıcı giden kutusu (`account_edit`) kullanılır; ikisi de
//! "Kaydedildiği çalma listesi" sayfasıyla aynı işlevlerdir.
//!
//! Düzenleme kipi: satır çıkarma ve sürükleyerek sıralama, var olan işlevlerle
//! (`remove_playlist_rows`, `reorder_local_playlist`, `account_edit::move_entry`).

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use flowy_core::{Join, track_key};
use flowy_plugin_api::{MetadataProvider, SearchResults, Track};
use flowy_store::{EntryRef, Store};
use slint::{ComponentHandle, Model, ModelRc, VecModel};

use super::{
    PagesCtl, PlaylistSort, SortField, list_edit_toast, post_pages, sort_setting, toast,
    toast_owned, with_pages,
};
use crate::i18n::t;
use crate::meta::guarded;
use crate::pages::search::{DEBOUNCE, debounce_key};
use crate::{AddRow, AddSheet, AppWindow, DetailState, warn};

/// Öneri bölümlerinin ve sonuç listesinin boyu.
const RECENT: usize = 20;
const LIKED: usize = 60;
const FOUND: usize = 60;

/// Sayfanın yazdığı liste. Açılışta belirlenir, sonradan yeniden seçilmez.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum AddTarget {
    Local(i64),
    Account { host: String, list: String },
}

#[derive(Default)]
pub(super) struct AddState {
    target: Option<AddTarget>,
    /// Satırlarla aynı sırada.
    tracks: Vec<Track>,
    rows: Rc<VecModel<AddRow>>,
    /// Yeni sorgu, yeni açılış ya da kapanış eski yanıtları geçersiz kılar.
    epoch: u64,
    query: String,
    /// Bu sorgunun sonuçlarında bir satıra dokunuldu: satırlar artık yer değiştirmez.
    touched: bool,
    timer: slint::Timer,
    op_seq: u64,
    /// Sonucu beklenen dokunuşlar (şarkı → son işlem): üyelik okuması bu satırlara yazılmaz.
    pending: HashMap<String, u64>,
}

/// Düzenleme kipinin durumu.
#[derive(Default)]
pub(super) struct EditState {
    /// Kipe girmeden önceki sıralama (geçici olarak listenin kendi sırası gösteriliyorsa).
    sort: Option<PlaylistSort>,
    /// Aynısı, bağlı bilgisayarın listesinde.
    lan_sort: Option<PlaylistSort>,
    grab: Option<Grab>,
}

/// Tutamaca basıldığı andaki satır ve listenin satırları: araya giren bir değişiklikte eski
/// dizinlerle yazılmaz.
struct Grab {
    index: usize,
    rows: Rows,
}

#[derive(PartialEq)]
enum Rows {
    Local(Vec<EntryRef>),
    Account(Vec<(String, Option<String>)>),
}

/// Her şarkı hedef listede mi; `None`: bu listeye yazılamaz (telefonun dosyası bilgisayara).
pub(super) fn membership(st: &Store, target: &AddTarget, tracks: &[Track]) -> Vec<Option<bool>> {
    match target {
        AddTarget::Local(id) => {
            let have: HashSet<String> = st
                .playlist_tracks(*id)
                .unwrap_or_default()
                .iter()
                .map(track_key)
                .collect();
            tracks
                .iter()
                .map(|t| Some(have.contains(&track_key(t))))
                .collect()
        }
        AddTarget::Account { host, list } => {
            crate::account_edit::songs_in_list(st, host, list, tracks)
        }
    }
}

/// Şarkıyı hedef listeye ekler ya da listedeki bütün kopyalarını çıkarır.
pub(super) fn set_member(
    st: &Store,
    target: &AddTarget,
    track: &Track,
    add: bool,
) -> Result<(), String> {
    let one = std::slice::from_ref(track);
    match target {
        AddTarget::Local(id) => {
            let done = if add {
                st.add_to_playlist(*id, one)
            } else {
                st.remove_tracks_from_playlist(*id, one).map(|_| ())
            };
            done.map_err(|e| {
                warn(format!("ekle sayfası liste işlemi: {e:#}"));
                if add {
                    t("Listeye eklenemedi").to_string()
                } else {
                    t("Listeden çıkarılamadı").to_string()
                }
            })
        }
        AddTarget::Account { host, list } if add => {
            crate::account_edit::add_to_playlist(st, host, list, one).map(|_| ())
        }
        AddTarget::Account { host, list } => {
            crate::account_edit::remove_song(st, host, list, track).map(|_| ())
        }
    }
}

/// Boş aramada gösterilenler: son çalınanlar, sonra beğenilenler (tekrarsız). İkinci değer
/// ilk bölümün boyudur.
pub(super) fn suggestions(st: &Store) -> (Vec<Track>, usize) {
    let mut seen = HashSet::new();
    let recent = st
        .recent_plays(RECENT * 5)
        .unwrap_or_default()
        .into_iter()
        .map(|(t, _)| t);
    let mut out: Vec<Track> = recent
        .filter(|t| seen.insert(track_key(t)))
        .take(RECENT)
        .collect();
    let n = out.len();
    let liked = crate::pages::library::liked_for_ui(st).unwrap_or_default();
    out.extend(
        liked
            .into_iter()
            .filter(|t| seen.insert(track_key(t)))
            .take(LIKED),
    );
    (out, n)
}

/// İşi hedefin deposunda çalıştırır (bilgisayar listesi alıcının deposundadır).
fn on_target<R>(st: &Store, target: &AddTarget, f: impl FnOnce(&Store) -> R) -> Option<R> {
    match target {
        AddTarget::Local(_) => Some(f(st)),
        AddTarget::Account { .. } => {
            let service = crate::pages::devices::service()?;
            Some(f(service.receiver().store()))
        }
    }
}

impl PagesCtl {
    // --- Ekle sayfası ---

    fn add_target(&self) -> Option<AddTarget> {
        if let Some(id) = self.local_playlist_id() {
            return Some(AddTarget::Local(id));
        }
        self.account_playlist_route()
            .map(|(host, list)| AddTarget::Account { host, list })
    }

    pub(super) fn add_open(&mut self) {
        let Some(target) = self.add_target() else {
            return;
        };
        let Some(ui) = self.ui() else { return };
        self.enrich_drop_suggestions(false);
        self.add.target = Some(target);
        self.add.pending.clear();
        let s = ui.global::<AddSheet>();
        s.set_list_name(ui.global::<DetailState>().get_title());
        s.set_query("".into());
        s.set_open(true);
        self.prepare_search();
        self.add_edited("");
    }

    /// Kutudaki metin değişti.
    pub(super) fn add_edited(&mut self, text: &str) {
        let Some(ui) = self.ui() else { return };
        self.add.epoch += 1;
        self.add.touched = false;
        self.add.timer.stop();
        let epoch = self.add.epoch;
        let s = ui.global::<AddSheet>();
        match debounce_key(text) {
            None => {
                self.add.query.clear();
                s.set_status(0);
                self.add_marked(epoch, suggestions, |p, tracks, marks, recent| {
                    p.add_show(tracks, marks, Some(recent));
                });
            }
            Some(q) => {
                self.add.query = q;
                s.set_status(1);
                self.add_set_rows(Vec::new(), Vec::new());
                self.add
                    .timer
                    .start(slint::TimerMode::SingleShot, DEBOUNCE, move || {
                        with_pages(|p| p.add_fetch(epoch))
                    });
            }
        }
    }

    /// `load` şarkıları okur, aynı sırada üyelikleri de okunur; `show` arayüzde çalışır.
    fn add_marked<X: Send + 'static>(
        &self,
        epoch: u64,
        load: impl FnOnce(&Store) -> (Vec<Track>, X) + Send + 'static,
        show: impl FnOnce(&mut PagesCtl, Vec<Track>, Vec<Option<bool>>, X) + Send + 'static,
    ) {
        let Some(target) = self.add.target.clone() else {
            return;
        };
        self.store(move |st| {
            let (tracks, extra) = load(st);
            let marks = on_target(st, &target, |s| membership(s, &target, &tracks))
                .unwrap_or_else(|| vec![None; tracks.len()]);
            post_pages(move |p| {
                if epoch == p.add.epoch {
                    show(p, tracks, marks, extra);
                }
            });
        });
    }

    fn add_fetch(&mut self, epoch: u64) {
        if epoch != self.add.epoch || self.add.query.is_empty() {
            return;
        }
        let q = self.add.query.clone();
        // Kendi şarkıların beklemeden gelir (çevrimdışıyken de).
        super::search_ctl::own_results(&self.store_tx, q.clone(), move |r| {
            post_pages(move |p| p.add_results(epoch, r, false));
        });
        let Some(meta) = self.meta.clone() else {
            // Müzik servisi hazır değil: kendi şarkıların kalır, yoksa "Yeniden dene" görünür.
            self.retry_core();
            super::search_ctl::on_search_thread(&self.store_tx, move |_| {
                post_pages(move |p| p.add_failed(epoch));
            });
            return;
        };
        let tx = self.store_tx.clone();
        meta.clone().spawn(async move {
            let yt = meta.yt.clone();
            let q2 = q.clone();
            let res = guarded(async move { yt.search(&q2).await }).await;
            super::search_ctl::personalized(&tx, q, Join::Library, res, move |res, early| {
                post_pages(move |p| match res {
                    // Ara sıra gösterilmez: sıralanmış sonuç hemen ardından gelir.
                    Ok(_) if early => {}
                    Ok((r, _)) => p.add_results(epoch, r, true),
                    Err(e) => {
                        warn(format!("listeye ekleme araması başarısız: {e}"));
                        // Kendi şarkıların sonucu üyelik okumasında olabilir: ardından sorulur.
                        p.store(move |_| post_pages(move |p| p.add_failed(epoch)));
                    }
                });
            });
        });
    }

    /// `last`: ağ yanıtı (son söz); değilse yalnız kendi şarkıların.
    pub(super) fn add_results(&mut self, epoch: u64, r: SearchResults, last: bool) {
        if epoch != self.add.epoch || (r.tracks.is_empty() && !last) {
            return;
        }
        self.add_marked(
            epoch,
            move |_| (r.tracks, ()),
            move |p, tracks, marks, ()| p.add_found(tracks, marks, last),
        );
    }

    pub(super) fn add_found(&mut self, tracks: Vec<Track>, marks: Vec<Option<bool>>, last: bool) {
        if self.add.touched {
            // Seçim başladı: satırlar yerinde kalır, yeniler sona eklenir.
            let fresh: HashSet<String> = flowy_store::new_songs(&self.add.tracks, tracks.clone())
                .iter()
                .map(track_key)
                .collect();
            for (track, mark) in tracks.into_iter().zip(marks) {
                if let Some(added) = mark
                    && self.add.tracks.len() < FOUND
                    && fresh.contains(&track_key(&track))
                {
                    self.add.rows.push(add_row(&track, added, 0));
                    self.add.tracks.push(track);
                }
            }
        } else {
            self.add_show(tracks, marks, None);
        }
        if let Some(ui) = self.ui() {
            let none = self.add.tracks.is_empty();
            let s = ui.global::<AddSheet>();
            s.set_status(match (none, last) {
                (false, _) => 0,
                (true, true) => 3,
                (true, false) => 1,
            });
        }
    }

    fn add_failed(&mut self, epoch: u64) {
        if epoch == self.add.epoch
            && self.add.tracks.is_empty()
            && let Some(ui) = self.ui()
        {
            ui.global::<AddSheet>().set_status(4);
        }
    }

    pub(super) fn add_retry(&mut self) {
        let q = self.add.query.clone();
        self.add_edited(&q);
    }

    /// Satırları baştan gösterir; yazılamayan şarkılar hiç gösterilmez. `recent`: öneriler, ilk
    /// bölümün boyu.
    pub(super) fn add_show(
        &mut self,
        tracks: Vec<Track>,
        marks: Vec<Option<bool>>,
        recent: Option<usize>,
    ) {
        let mut rows = Vec::new();
        let mut kept = Vec::new();
        let mut last = 0;
        for (i, (track, mark)) in tracks.into_iter().zip(marks).enumerate() {
            let Some(added) = mark else { continue };
            let group = recent.map_or(0, |n| if i < n { 1 } else { 2 });
            let section = if group == last { 0 } else { group };
            last = group;
            if recent.is_none() && kept.len() == FOUND {
                break;
            }
            rows.push(add_row(&track, added, section));
            kept.push(track);
        }
        self.add_set_rows(kept, rows);
    }

    fn add_set_rows(&mut self, tracks: Vec<Track>, rows: Vec<AddRow>) {
        self.add.tracks = tracks;
        self.add.rows.set_vec(rows);
        if let Some(ui) = self.ui() {
            let s = ui.global::<AddSheet>();
            s.set_rows(ModelRc::from(self.add.rows.clone()));
            s.set_top_seq(s.get_top_seq().wrapping_add(1));
        }
    }

    pub(super) fn add_toggle(&mut self, index: i32, key: &str) {
        let Some(target) = self.add.target.clone() else {
            return;
        };
        let Some(i) = usize::try_from(index)
            .ok()
            .filter(|&i| self.add.tracks.get(i).is_some_and(|t| track_key(t) == key))
        else {
            return;
        };
        let (Some(mut row), track) = (self.add.rows.row_data(i), self.add.tracks[i].clone()) else {
            return;
        };
        self.add.touched = true;
        let add = !row.added;
        row.added = add;
        self.add.rows.set_row_data(i, row);
        self.add.op_seq += 1;
        let seq = self.add.op_seq;
        let key = key.to_string();
        self.add.pending.insert(key.clone(), seq);
        self.store(move |st| {
            let one = std::slice::from_ref(&track);
            let (done, has) = on_target(st, &target, |s| {
                (
                    set_member(s, &target, &track, add),
                    membership(s, &target, one)[0],
                )
            })
            .unwrap_or_else(|| (Err(t("Listeye eklenemedi").to_string()), None));
            post_pages(move |p| p.add_applied(&target, &key, seq, done, has));
        });
    }

    /// İşlem bitti: aynı şarkıda yalnız son dokunuşun sonucu yazılır; satır gerçek durumu gösterir.
    pub(super) fn add_applied(
        &mut self,
        target: &AddTarget,
        key: &str,
        seq: u64,
        done: Result<(), String>,
        has: Option<bool>,
    ) {
        if let Err(msg) = done {
            toast_owned(msg);
        }
        if self.add.target.as_ref() == Some(target) && self.add.pending.get(key) == Some(&seq) {
            self.add.pending.remove(key);
            self.add_mark(key, has.unwrap_or(false));
        }
        match target {
            AddTarget::Local(id) => self.refresh_playlist_after_edit(*id),
            AddTarget::Account { .. } => self.lan_changed(),
        }
    }

    fn add_mark(&self, key: &str, added: bool) {
        for (i, track) in self.add.tracks.iter().enumerate() {
            if track_key(track) == key
                && let Some(mut row) = self.add.rows.row_data(i)
                && row.added != added
            {
                row.added = added;
                self.add.rows.set_row_data(i, row);
            }
        }
    }

    /// Açık liste arkadan yenilendi: işaretler gerçek duruma getirilir, satırlar yerinde kalır.
    pub(super) fn add_refresh_marks(&self) {
        if self.add.target.is_none() || self.add.tracks.is_empty() {
            return;
        }
        let tracks = self.add.tracks.clone();
        self.add_marked(
            self.add.epoch,
            move |_| (tracks, ()),
            |p, tracks, marks, ()| p.add_marks_loaded(&tracks, &marks),
        );
    }

    pub(super) fn add_marks_loaded(&mut self, tracks: &[Track], marks: &[Option<bool>]) {
        for (track, mark) in tracks.iter().zip(marks) {
            let key = track_key(track);
            if let Some(added) = mark
                && !self.add.pending.contains_key(&key)
            {
                self.add_mark(&key, *added);
            }
        }
    }

    /// Sayfa kapandı: satırlar ve kapakları bırakılır, yoldaki yanıtlar yok sayılır.
    pub(super) fn add_closed(&mut self) {
        self.add.epoch += 1;
        self.add.timer.stop();
        self.add.target = None;
        self.add.pending.clear();
        self.add.query.clear();
        self.add_set_rows(Vec::new(), Vec::new());
    }

    // --- Düzenleme kipi ---

    pub(super) fn edit_songs(&mut self, on: bool) {
        let Some(ui) = self.ui() else { return };
        let d = ui.global::<DetailState>();
        self.edit.grab = None;
        if !on {
            d.set_editing(false);
            // Yalnız düzenlemek için değiştirilen görünüm geri gelir.
            if let (Some(sort), Some(view)) = (self.edit.sort.take(), &mut self.local_view) {
                view.sort = sort;
                self.show_local_playlist();
            } else if let Some(sort) = self.edit.lan_sort.take() {
                self.lan_edit_end(sort);
            }
            return;
        }
        if self.add_target().is_none() {
            return;
        }
        d.set_filter_query("".into());
        d.set_filter_open(false);
        // Düzenlerken yalnız listenin satırları görünür.
        self.enrich_dismiss();
        d.set_editing(true);
        // Ada ya da sanatçıya göre dizilmiş görünümde sürüklemek yanlış sıra yazardı: düzenlerken
        // listenin kendi sırası gösterilir. Kayıtlı sıralama ancak bir satır taşınınca değişir.
        if let Some(view) = &mut self.local_view
            && !matches!(view.sort.field, SortField::Added)
        {
            self.edit.sort = Some(std::mem::take(&mut view.sort));
            self.show_local_playlist();
            toast(t("Düzenlerken listenin kendi sırası gösterilir"));
        } else if let Some(sort) = self.lan_edit_begin() {
            self.edit.lan_sort = Some(sort);
            toast(t("Düzenlerken listenin kendi sırası gösterilir"));
        }
    }

    /// Ekrandaki satır hâlâ bu şarkı mı?
    fn edit_row(&self, index: i32, key: &str) -> Option<(usize, Track)> {
        let i = usize::try_from(index).ok()?;
        let track = self.lists.get("detail")?.get(i)?;
        (track_key(track) == key).then(|| (i, track.clone()))
    }

    pub(super) fn edit_remove(&mut self, index: i32, key: &str) {
        let Some((i, track)) = self.edit_row(index, key) else {
            return;
        };
        if let Some(id) = self.local_playlist_id() {
            let Some(view) = &mut self.local_view else {
                return;
            };
            if i >= view.rows.len() {
                return;
            }
            let uid = view.rows.remove(i).entry_uid;
            view.entries
                .retain(|e| e.entry_uid.as_deref() != Some(uid.as_str()));
            self.edit_drop_row(i);
            // Satır kimliğiyle bulunur: art arda çıkarmada önceki işlem konumları kaydırmış
            // olabilir, ama kimlik hep aynı satırda kalır.
            self.remove_playlist_rows_found(id, move |st| {
                let entry = st
                    .playlist_entries(id)?
                    .into_iter()
                    .find(|e| e.entry_uid.as_deref() == Some(uid.as_str()))
                    .filter(|e| track_key(&e.track) == track_key(&track));
                Ok(entry.and_then(|e| e.entry_ref()).into_iter().collect())
            });
            return;
        }
        let Some(row) = self.account_row_at(i, &track) else {
            toast_owned(crate::account_edit::row_changed());
            self.lan_changed();
            return;
        };
        if self.account_remove_row(&row, &track) {
            if let Some(rows) = &mut self.account_rows {
                rows.rows.remove(i);
            }
            self.lan_row_removed(i);
            self.edit_drop_row(i);
        }
    }

    /// Çıkarılan satır ekrandan hemen kalkar; ardından gelen yenileme gerçek listeyi gösterir.
    fn edit_drop_row(&mut self, i: usize) {
        if let Some(tracks) = self.lists.get_mut("detail") {
            tracks.remove(i);
        }
        self.clear_playlist_selection();
        if let Some(ui) = self.ui() {
            let model = ui.global::<DetailState>().get_tracks();
            if let Some(rows) = model.as_any().downcast_ref::<VecModel<crate::TrackRow>>()
                && i < rows.row_count()
            {
                rows.remove(i);
            }
        }
    }

    fn edit_rows(&self) -> Option<Rows> {
        if self.local_playlist_id().is_some() {
            return self
                .local_view
                .as_ref()
                .map(|v| Rows::Local(v.rows.clone()));
        }
        let (host, list) = self.account_playlist_route()?;
        let rows = self.account_rows.as_ref()?;
        (rows.host == host && rows.playlist == list).then(|| Rows::Account(rows.rows.clone()))
    }

    pub(super) fn edit_grab(&mut self, index: i32, key: &str) {
        self.edit.grab = self.edit_row(index, key).and_then(|(index, _)| {
            Some(Grab {
                index,
                rows: self.edit_rows()?,
            })
        });
    }

    pub(super) fn edit_drop(&mut self, gap: i32) {
        let (Some(grab), Ok(gap)) = (self.edit.grab.take(), usize::try_from(gap)) else {
            return;
        };
        let from = grab.index;
        match grab.rows {
            Rows::Local(rows) => {
                if gap > rows.len() || crate::drag::is_noop(rows.len(), &[from], gap) {
                    return;
                }
                // Sıra gerçekten değişiyor: listenin kendi sırası artık kayıtlı görünümdür.
                if self.edit.sort.take().is_some()
                    && let Some(id) = self.local_playlist_id()
                {
                    self.store(move |st| {
                        if let Err(e) = st.set(&sort_setting(id), &PlaylistSort::default()) {
                            warn(format!("liste sıralaması kaydedilemedi: {e:#}"));
                        }
                    });
                }
                self.reorder_local_playlist(vec![from], rows, gap);
            }
            Rows::Account(rows) => {
                if gap > rows.len() || crate::drag::is_noop(rows.len(), &[from], gap) {
                    return;
                }
                if self.edit_rows() != Some(Rows::Account(rows)) {
                    toast(t("Liste değişti, yeniden sürükle"));
                    return;
                }
                self.edit_move_account(from, gap);
            }
        }
    }

    /// Bilgisayardaki listede satırı taşır (menüdeki "Bir yukarı taşı" ile aynı işlem).
    fn edit_move_account(&mut self, from: usize, gap: usize) {
        let Some((track, len)) = self
            .lists
            .get("detail")
            .and_then(|v| Some((v.get(from)?.clone(), v.len())))
        else {
            return;
        };
        let Some(row) = self.account_row_at(from, &track) else {
            toast_owned(crate::account_edit::row_changed());
            self.lan_changed();
            return;
        };
        if !self.account_move_after(&row, &track, gap.checked_sub(1)) {
            return;
        }
        if self.edit.lan_sort.take().is_some() {
            self.lan_own_order_saved();
        }
        let order = crate::drag::moved_order(len, &[from], gap);
        self.lan_rows_moved(&order);
        if let Some(rows) = &mut self.account_rows {
            let old = std::mem::take(&mut rows.rows);
            rows.rows = order.iter().filter_map(|&i| old.get(i).cloned()).collect();
        }
        if let Some(tracks) = self.lists.get_mut("detail") {
            let old = std::mem::take(tracks);
            *tracks = order.iter().filter_map(|&i| old.get(i).cloned()).collect();
        }
        if let Some(ui) = self.ui() {
            super::drag_ctl::place_rows(&ui.global::<DetailState>().get_tracks(), &order);
        }
    }

    /// Başka sayfa açılıyor.
    pub(super) fn edit_reset(&mut self) {
        self.edit = EditState::default();
        let Some(ui) = self.ui() else { return };
        ui.global::<DetailState>().set_editing(false);
        ui.global::<DetailState>().set_songs_edit(false);
        let s = ui.global::<AddSheet>();
        if s.get_open() {
            s.set_open(false);
            self.add_closed();
        }
    }

    /// Kaydedilen iş testte elle çalıştırılır; başarısızlığı burada söylenir.
    fn remove_playlist_rows_found(
        &self,
        id: i64,
        find: impl FnOnce(&Store) -> anyhow::Result<Vec<EntryRef>> + Send + 'static,
    ) {
        self.store(move |st| match find(st) {
            Ok(rows) if rows.is_empty() => {
                // Satır bu arada başka bir cihazda çıkarılmış.
                post_pages(move |p| p.refresh_playlist_after_edit(id));
            }
            Ok(rows) => super::rows_removed(id, st.remove_playlist_rows(id, &rows)),
            Err(e) => {
                warn(format!("listeden çıkarılamadı: {e:#}"));
                list_edit_toast(&e, t("Şarkılar listeden çıkarılamadı"));
                post_pages(move |p| p.refresh_playlist_after_edit(id));
            }
        });
    }
}

fn add_row(track: &Track, added: bool, section: i32) -> AddRow {
    let row = crate::pages::track_row(track, 0, false);
    AddRow {
        key: row.key,
        title: row.title,
        artist: row.artist,
        art: Default::default(),
        art_url: row.art_url,
        added,
        section,
    }
}

/// Ekle sayfası ve düzenleme kipi geri çağrıları (controller.rs `wire`).
pub(super) fn wire(ui: &AppWindow) {
    let s = ui.global::<AddSheet>();
    s.on_show(|| with_pages(|p| p.add_open()));
    s.on_edited(|q| with_pages(|p| p.add_edited(&q)));
    s.on_toggle(|i, key| with_pages(|p| p.add_toggle(i, &key)));
    s.on_retry(|| with_pages(|p| p.add_retry()));
    s.on_closed(|| with_pages(|p| p.add_closed()));
    let d = ui.global::<DetailState>();
    d.on_edit_songs(|on| with_pages(|p| p.edit_songs(on)));
    d.on_edit_remove(|i, key| with_pages(|p| p.edit_remove(i, &key)));
    d.on_edit_grab(|i, key| with_pages(|p| p.edit_grab(i, &key)));
    d.on_edit_drop(|gap| with_pages(|p| p.edit_drop(gap)));
}
