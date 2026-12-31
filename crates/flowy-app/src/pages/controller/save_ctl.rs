//! Telefon "Kaydedildiği çalma listesi" sayfası: "+" düğmesi şarkıyı hemen Beğenilenlere ekler
//! ve bu sayfayı açar; Beğenilenler ve her yerel liste için şarkının orada olup olmadığı
//! gösterilir, satıra dokunmak ekler ya da çıkarır. Beğeni, `ToggleLike` komutuyla (kalp
//! düğmesiyle aynı yol), liste ekleme/çıkarma `Store` işlemleriyle (menüdeki "Listeye ekle"
//! ile aynı işlev) yapılır.
//!
//! Kural (controller.rs): `with_shell` yalnız arayüz geri çağrılarından ya da `post_pages`
//! içinden çağrılır.

use std::rc::Rc;

use flowy_core::{AppCommand, track_key};
use flowy_plugin_api::Track;
use flowy_store::{AddMode, AddOutcome, LibrarySort};
use slint::{ComponentHandle, Model, ModelRc, VecModel};

use super::{PagesCtl, post_pages, toast, toast_owned};
use crate::i18n::{t, tf, tn};
use crate::{SaveRow, SaveSheet, warn};

#[derive(Default)]
pub(super) struct SaveState {
    /// Sayfanın açıldığı şarkı.
    track: Option<Track>,
    /// Satır 1.. için yerel liste kimlikleri (satır 0 Beğenilenler).
    lists: Vec<i64>,
    /// Bilgisayardaki liste satırları (yerel listelerden sonra gelir).
    account: Vec<crate::account_edit::AccountPickRow>,
    /// Eski okumaların sonucu yeni sayfayı ezmesin.
    epoch: u64,
    rows: Rc<VecModel<SaveRow>>,
    desktop_tracks: Vec<Track>,
    desktop_lists: Vec<(i64, crate::PickerRow)>,
    query: String,
    pending: Option<i64>,
    // Sürükleyip bırakmada bekleyen yinelenen şarkı sorusu: liste, adı, şarkılar.
    drop_ask: Option<(i64, String, Vec<Track>, Option<flowy_store::EntryRef>)>,
    desktop_epoch: u64,
    toggle_existing: bool,
    history: EditHistory,
    history_busy: bool,
    /// Beğenilenler satırında gösterilen sayı (Store'dan okunan gerçek sayı).
    liked_shown: usize,
    /// Satır işlemlerinin sıra numarası: aynı satırda yalnız en son dokunuşun sonucu uygulanır.
    op_seq: u64,
    latest_op: std::collections::HashMap<String, u64>,
}

/// Yerel liste satırı işleminin sonucu (arka plan işçisinden).
struct Applied {
    epoch: u64,
    seq: u64,
    id: i64,
    name: String,
    add: bool,
    /// Şarkı işlemden sonra listede mi (Store'dan okunan gerçek durum; okunamadıysa `None`).
    has: Option<bool>,
    count: usize,
    result: anyhow::Result<()>,
}

impl PagesCtl {
    /// Çalan şarkı için sayfayı açar.
    pub(super) fn save_open_now(&mut self) {
        if let Some(track) = self.now_track.clone() {
            self.save_open(track);
        }
    }

    /// Liste satırındaki şarkı için sayfayı açar.
    pub(super) fn save_open_row(&mut self, list: &str, index: usize) {
        self.note_search_touch(list);
        if let Some(track) = self.lists.get(list).and_then(|v| v.get(index)).cloned() {
            self.save_open(track);
        }
    }

    fn save_open(&mut self, track: Track) {
        self.save.epoch += 1;
        self.save.latest_op.clear();
        let epoch = self.save.epoch;
        let key = track_key(&track);
        let pick_track = track.clone();
        // "+" önce beğeniyi gönderir; sonucu beklemeden sayfa beğenilmiş gösterir.
        self.save.track = Some(track);
        self.store(move |st| {
            let liked_count = crate::pages::library::liked_count_ui(st).unwrap_or(0);
            let lists = st
                .playlists_sorted(LibrarySort::Recent)
                .unwrap_or_default()
                .into_iter()
                .map(|p| {
                    let has = st
                        .playlist_tracks(p.id)
                        .map(|v| v.iter().any(|t| track_key(t) == key))
                        .unwrap_or(false);
                    // Kapak: kitaplıktakiyle aynı kural (ilk şarkıların mozaiği), satır boyutunda.
                    let art = crate::pages::mosaic_art_url(
                        &st.playlist_head(p.id, crate::pages::MOSAIC_SCAN)
                            .unwrap_or_default(),
                        crate::pages::ROW_ART_PX,
                    );
                    (p.id, p.name, p.track_count as usize, has, art)
                })
                .collect::<Vec<_>>();
            // Eşleşmiş bilgisayarın listeleri: düzenleme açıksa seçilebilir, değilse gri + ipucu.
            let (account, account_art) = crate::pages::devices::service()
                .map(|s| {
                    let store = s.receiver().store();
                    let pick =
                        crate::account_edit::account_pick(store, std::slice::from_ref(&pick_track));
                    let art: Vec<String> = pick
                        .rows
                        .iter()
                        .map(|r| {
                            if r.id.is_empty() {
                                return String::new();
                            }
                            let jsons = store
                                .lan_mirror_playlist_entries_head(
                                    &r.host_id,
                                    &r.id,
                                    crate::pages::MOSAIC_SCAN,
                                )
                                .unwrap_or_default();
                            crate::pages::library::lan_cover_url_px(
                                store,
                                &r.host_id,
                                &jsons,
                                crate::pages::ROW_ART_PX,
                            )
                        })
                        .collect();
                    (pick, art)
                })
                .unwrap_or_default();
            post_pages(move |p| p.save_show(epoch, liked_count, lists, account, account_art));
        });
    }

    fn save_show(
        &mut self,
        epoch: u64,
        liked_count: usize,
        lists: Vec<(i64, String, usize, bool, String)>,
        account: crate::account_edit::AccountPick,
        account_art: Vec<String>,
    ) {
        if epoch != self.save.epoch {
            return;
        }
        let Some(ui) = self.ui() else { return };
        self.save.liked_shown = liked_count;
        // Kalp gerçek durumu gösterir ("+" beğeniyi sonuçlanmadan açılır; sonuç gelince
        // `save_heart_changed` düzeltir, reddedilen beğeni dolu görünmez).
        let hearted = self
            .save
            .track
            .as_ref()
            .is_some_and(|t| self.is_hearted(&track_key(t)));
        let mut rows = vec![SaveRow {
            name: t("Beğenilen şarkılar").into(),
            detail: tn("{n} şarkı", liked_count).into(),
            kind: 0,
            contains: hearted,
            art_url: Default::default(),
            art: Default::default(),
        }];
        self.save.lists.clear();
        for (id, name, count, has, art) in lists {
            self.save.lists.push(id);
            rows.push(SaveRow {
                name: name.into(),
                detail: tn("{n} şarkı", count).into(),
                kind: 1,
                contains: has,
                art_url: art.into(),
                art: Default::default(),
            });
        }
        rows.extend(account.rows.iter().enumerate().map(|(i, a)| {
            let mut row = account_save_row(a, &account.rows);
            row.art_url = account_art.get(i).cloned().unwrap_or_default().into();
            row
        }));
        self.save.account = account.rows;
        self.save.rows.set_vec(rows);
        let s = ui.global::<SaveSheet>();
        s.set_hint(crate::pages::ui_text(&account.hint));
        s.set_rows(ModelRc::from(self.save.rows.clone()));
        s.set_open(true);
    }

    /// Sayfa kapandı: satırlardaki kapaklar bırakılır (geç gelen görsel kapalı sayfaya yazılmaz).
    pub(super) fn save_release_art(&mut self) {
        for i in 0..self.save.rows.row_count() {
            if let Some(mut r) = self.save.rows.row_data(i)
                && (!r.art_url.is_empty() || r.art.size().width > 0)
            {
                r.art_url = Default::default();
                r.art = Default::default();
                self.save.rows.set_row_data(i, r);
            }
        }
    }

    /// Satıra dokunuldu: Beğenilenler satırı beğeniyi, liste satırı listeye ekleme/çıkarmayı
    /// değiştirir.
    pub(super) fn save_toggle(&mut self, row: i32) {
        let Some(track) = self.save.track.clone() else {
            return;
        };
        let Ok(i) = usize::try_from(row) else { return };
        let Some(mut data) = self.save.rows.row_data(i) else {
            return;
        };
        if i == 0 {
            let cmd = AppCommand::ToggleLike(track);
            if self.pc_only_like_blocked(&cmd) {
                // Hesap beğenisi giden kutusuna yazıldıysa ya da reddedildiyse satır gerçek
                // durumu gösterir (`load_liked` bitince `save_heart_changed` çalışır).
                return;
            }
            // Satır tahmin edilmez: beğeni yazılınca `LikedChanged` gelir ve kalp ile sayı
            // gerçek durumdan güncellenir.
            let _ = self.try_send(cmd);
            return;
        }
        if i > self.save.lists.len() {
            self.save_toggle_account(i, i - 1 - self.save.lists.len(), track, data);
            return;
        }
        let Some(id) = self.save.lists.get(i - 1).copied() else {
            return;
        };
        let add = !data.contains;
        let name = data.name.to_string();
        data.contains = add;
        self.save.rows.set_row_data(i, data);
        let epoch = self.save.epoch;
        let seq = self.save_next_op(format!("l:{id}"));
        let key = track_key(&track);
        self.store(move |st| {
            let result = if add {
                st.add_to_playlist(id, std::slice::from_ref(&track))
            } else {
                // Okuma ve silme tek yazma işleminde: arada taşınan satırlar karışmaz.
                st.remove_tracks_from_playlist(id, std::slice::from_ref(&track))
                    .map(|_| ())
            };
            let tracks = st.playlist_tracks(id).ok();
            let has = tracks
                .as_ref()
                .map(|v| v.iter().any(|t| track_key(t) == key));
            let count = tracks.map(|v| v.len()).unwrap_or(0);
            post_pages(move |p| {
                p.save_applied(Applied {
                    epoch,
                    seq,
                    id,
                    name,
                    add,
                    has,
                    count,
                    result,
                })
            });
        });
    }

    /// Satır için yeni işlem numarası verir; sonuç geldiğinde yalnız en sonuncusu uygulanır.
    fn save_next_op(&mut self, row_key: String) -> u64 {
        self.save.op_seq += 1;
        self.save.latest_op.insert(row_key, self.save.op_seq);
        self.save.op_seq
    }

    fn save_is_latest(&self, row_key: &str, seq: u64) -> bool {
        self.save.latest_op.get(row_key) == Some(&seq)
    }

    /// Beğeni kümeleri değişti (`LikedChanged` ya da `load_liked` bitişi): Beğenilenler satırının
    /// kalbi gerçek durumdan okunur, sayı Store'dan yeniden sayılır.
    pub(super) fn save_heart_changed(&mut self) {
        let Some(track) = self.save.track.as_ref() else {
            return;
        };
        if self.save.rows.row_count() == 0 {
            return;
        }
        let hearted = self.is_hearted(&track_key(track));
        if let Some(mut row) = self.save.rows.row_data(0)
            && row.contains != hearted
        {
            row.contains = hearted;
            self.save.rows.set_row_data(0, row);
        }
        let epoch = self.save.epoch;
        self.store(move |st| {
            let count = crate::pages::library::liked_count_ui(st).unwrap_or(0);
            post_pages(move |p| p.save_liked_count(epoch, count));
        });
    }

    /// Beğenilenler satırının sayısı (Store'dan okunan gerçek sayı).
    fn save_liked_count(&mut self, epoch: u64, count: usize) {
        if epoch != self.save.epoch || self.save.rows.row_count() == 0 {
            return;
        }
        self.save.liked_shown = count;
        if let Some(mut row) = self.save.rows.row_data(0) {
            row.detail = tn("{n} şarkı", count).into();
            self.save.rows.set_row_data(0, row);
        }
    }

    /// Bilgisayardaki bir liste satırına dokunuldu. Gri satır yalnız nedenini söyler; seçilebilir
    /// satır şarkıyı hesabın listesine ekler, işaretli satır çıkarır (kalıcı giden kutusu, `account_edit`).
    fn save_toggle_account(&mut self, row: usize, idx: usize, track: Track, mut data: SaveRow) {
        let Some(item) = self.save.account.get(idx).cloned() else {
            return;
        };
        if !item.enabled {
            let hint = self
                .ui()
                .map(|ui| ui.global::<SaveSheet>().get_hint().to_string())
                .filter(|h| !h.is_empty())
                .unwrap_or_else(|| crate::account_edit::edit_permission_hint(&item.host_label));
            toast_owned(hint);
            return;
        }
        let key = format!("a:{}:{}", item.host_id, item.id);
        let seq = self.save_next_op(key);
        // İşlem, satırın şimdi gösterdiği duruma göre seçilir (art arda dokunuşlar sırayla gider);
        // satır hemen döner, yazma arka plan işçisinde yapılır.
        let mut item = item;
        item.contains = data.contains;
        data.contains = !data.contains;
        self.save.rows.set_row_data(row, data);
        let epoch = self.save.epoch;
        self.store(move |_| {
            let Some(service) = crate::pages::devices::service() else {
                return;
            };
            let store = service.receiver().store();
            let done = crate::account_edit::toggle_song(store, &item, &track);
            let truth = crate::account_edit::account_pick(store, std::slice::from_ref(&track));
            post_pages(move |p| p.save_account_applied(epoch, seq, item, done, truth));
        });
    }

    /// Bilgisayar listesi işleminin sonucu: yalnız o satırın son dokunuşu uygulanır; satır
    /// gerçek durumu gösterir (liste salt okunur olduysa gri, kaybolduysa kalkar).
    fn save_account_applied(
        &mut self,
        epoch: u64,
        seq: u64,
        item: crate::account_edit::AccountPickRow,
        done: Result<crate::account_edit::AccountToggle, String>,
        truth: crate::account_edit::AccountPick,
    ) {
        let latest = epoch == self.save.epoch
            && self.save_is_latest(&format!("a:{}:{}", item.host_id, item.id), seq);
        match &done {
            Ok(crate::account_edit::AccountToggle::Added) => {
                toast_owned(tf("“{name}” listesine eklendi", &[("name", &item.name)]))
            }
            Ok(crate::account_edit::AccountToggle::Removed(_)) => toast_owned(tf(
                "“{name}” listesinden çıkarıldı",
                &[("name", &item.name)],
            )),
            Err(msg) => toast_owned(msg.clone()),
        }
        if latest
            && let Some(idx) = self
                .save
                .account
                .iter()
                .position(|a| a.host_id == item.host_id && a.id == item.id)
        {
            let row = 1 + self.save.lists.len() + idx;
            match truth
                .rows
                .iter()
                .find(|r| r.host_id == item.host_id && r.id == item.id)
            {
                Some(now) => {
                    self.save.account[idx] = now.clone();
                    let mut data = account_save_row(now, &truth.rows);
                    if let Some(old) = self.save.rows.row_data(row) {
                        data.art_url = old.art_url;
                        data.art = old.art;
                    }
                    self.save.rows.set_row_data(row, data);
                }
                None => {
                    // Liste bu arada bilgisayardan kalktı.
                    self.save.account.remove(idx);
                    self.save.rows.remove(row);
                }
            }
        }
        self.lan_changed();
    }

    fn save_applied(&mut self, a: Applied) {
        let Applied {
            epoch,
            seq,
            id,
            name,
            add,
            has,
            count,
            result,
        } = a;
        let ok = result.is_ok();
        if let Err(e) = &result {
            warn(format!("kaydet sayfası liste işlemi: {e:#}"));
        }
        // Art arda dokunuşlarda yalnız son işlemin sonucu satıra yazılır (gerçek üyelik + sayı).
        if epoch == self.save.epoch
            && self.save_is_latest(&format!("l:{id}"), seq)
            && let Some(pos) = self.save.lists.iter().position(|l| *l == id)
            && let Some(mut data) = self.save.rows.row_data(pos + 1)
        {
            data.contains = has.unwrap_or(if ok { add } else { !add });
            if ok {
                data.detail = tn("{n} şarkı", count).into();
            }
            self.save.rows.set_row_data(pos + 1, data);
        }
        if ok {
            toast_owned(if add {
                tf("“{name}” listesine eklendi", &[("name", &name)])
            } else {
                tf("“{name}” listesinden çıkarıldı", &[("name", &name)])
            });
            self.reload_library_and_sidebar();
        } else {
            toast(if add {
                t("Listeye eklenemedi")
            } else {
                t("Listeden çıkarılamadı")
            });
        }
    }

    /// "Yeni çalma listesi": ad sorulur, şarkı yeni listeye eklenir.
    pub(super) fn save_new_list(&mut self) {
        if let Some(track) = self.save.track.clone() {
            self.new_playlist_dialog(vec![track]);
        }
    }
}

/// Bilgisayar listesinin sayfa satırı: `kind` 2 seçilebilir, 3 gri.
fn account_save_row(
    a: &crate::account_edit::AccountPickRow,
    all: &[crate::account_edit::AccountPickRow],
) -> SaveRow {
    let placeholder = a.id.is_empty();
    SaveRow {
        name: if placeholder {
            a.name.as_str().into()
        } else {
            crate::account_edit::row_label_in(a, all).into()
        },
        detail: if placeholder {
            "".into()
        } else {
            tn("{n} şarkı", a.count as usize).into()
        },
        kind: if a.enabled { 2 } else { 3 },
        contains: a.contains,
        art_url: Default::default(),
        art: Default::default(),
    }
}

#[derive(Clone)]
struct ListEdit {
    id: i64,
    before: Vec<flowy_store::PlaylistEntry>,
    after: Vec<flowy_store::PlaylistEntry>,
}

#[derive(Default)]
struct EditHistory {
    undo: Vec<ListEdit>,
    redo: Vec<ListEdit>,
}
impl EditHistory {
    fn record(&mut self, edit: ListEdit) {
        self.redo.clear();
        self.undo.push(edit);
        if self.undo.len() > 32 {
            self.undo.remove(0);
        }
    }
    fn take(&mut self, redo: bool) -> Option<ListEdit> {
        if redo {
            self.redo.pop()
        } else {
            self.undo.pop()
        }
    }
    fn complete(&mut self, edit: ListEdit, redo: bool, ok: bool) {
        if redo == ok {
            self.undo.push(edit);
        } else {
            self.redo.push(edit);
        }
    }
}

pub(super) fn new_tracks(existing: &[Track], tracks: &[Track]) -> Vec<Track> {
    let keys: std::collections::HashSet<_> = existing.iter().map(track_key).collect();
    tracks
        .iter()
        .filter(|t| !keys.contains(&track_key(t)))
        .cloned()
        .collect()
}

fn picker_matches(name: &str, query: &str) -> bool {
    let fold = |s: &str| {
        s.to_lowercase()
            .replace(['ı', 'İ'], "i")
            .replace('\u{307}', "")
    };
    fold(name).contains(&fold(query.trim()))
}

impl PagesCtl {
    pub(super) fn desktop_picker(
        &mut self,
        tracks: Vec<Track>,
        x: f32,
        y: f32,
        toggle_existing: bool,
    ) {
        if tracks.is_empty() {
            return;
        }
        self.save.desktop_tracks = tracks.clone();
        self.save.desktop_epoch += 1;
        self.save.toggle_existing = toggle_existing;
        self.save.pending = None;
        self.save.drop_ask = None;
        self.save.query.clear();
        self.save.desktop_lists.clear();
        let Some(ui) = self.ui() else { return };
        let picker = ui.global::<crate::PlaylistPicker>();
        picker.set_x(x);
        picker.set_y(y);
        picker.set_duplicate(false);
        picker.set_query("".into());
        picker.set_rows(super::vec_model(Vec::new()));
        picker.set_open(true);
        self.refresh_picker();
    }
    fn refresh_picker(&mut self) {
        let tracks = self.save.desktop_tracks.clone();
        let epoch = self.save.desktop_epoch;
        if let Some(ui) = self.ui() {
            ui.global::<crate::PlaylistPicker>().set_busy(true);
        }
        self.store(move |st| {
            let rows = st
                .playlists_sorted(LibrarySort::Recent)
                .unwrap_or_default()
                .into_iter()
                .filter_map(|p| {
                    let existing = st.playlist_tracks(p.id).ok()?;
                    Some((
                        p.id,
                        p.name,
                        existing.len(),
                        new_tracks(&existing, &tracks).is_empty(),
                    ))
                })
                .collect::<Vec<_>>();
            post_pages(move |p| {
                if p.save.desktop_epoch != epoch {
                    return;
                }
                p.save.desktop_lists = rows
                    .into_iter()
                    .enumerate()
                    .map(|(i, (id, name, count, contains))| {
                        (
                            id,
                            crate::PickerRow {
                                name: name.into(),
                                detail: tn("{n} şarkı", count).into(),
                                contains,
                                index: i as i32,
                            },
                        )
                    })
                    .collect();
                p.publish_picker();
                if let Some(ui) = p.ui() {
                    ui.global::<crate::PlaylistPicker>().set_busy(false);
                }
            });
        });
    }
    fn publish_picker(&self) {
        if let Some(ui) = self.ui() {
            ui.global::<crate::PlaylistPicker>()
                .set_rows(super::vec_model(
                    self.save
                        .desktop_lists
                        .iter()
                        .filter(|(_, r)| picker_matches(r.name.as_str(), &self.save.query))
                        .map(|(_, r)| r.clone())
                        .collect(),
                ));
        }
    }
    pub(super) fn picker_search(&mut self, query: &str) {
        self.save.query = query.to_owned();
        self.publish_picker();
    }
    pub(super) fn picker_toggle(&mut self, index: i32) {
        let Some((id, row)) = usize::try_from(index)
            .ok()
            .and_then(|i| self.save.desktop_lists.get(i))
        else {
            return;
        };
        let id = *id;
        let remove = self.save.toggle_existing && row.contains;
        self.picker_apply(id, if remove { 3 } else { 4 });
    }
    /// Bırakılanlar arasında listede zaten olan var: seçicinin aynı sorusu, listesiz.
    pub(super) fn ask_duplicate_drop(
        &mut self,
        id: i64,
        name: String,
        tracks: Vec<Track>,
        before: Option<flowy_store::EntryRef>,
        has_new: bool,
    ) {
        let Some(ui) = self.ui() else { return };
        self.save.desktop_epoch += 1;
        self.save.pending = None;
        self.save.drop_ask = Some((id, name, tracks, before));
        let drag = ui.global::<crate::Drag>();
        let picker = ui.global::<crate::PlaylistPicker>();
        picker.set_x(drag.get_x());
        picker.set_y(drag.get_y());
        picker.set_busy(false);
        picker.set_rows(super::vec_model(Vec::new()));
        picker.set_has_new(has_new);
        picker.set_duplicate(true);
        picker.set_open(true);
    }
    pub(super) fn picker_decide(&mut self, decision: i32) {
        if let Some((id, name, tracks, before)) = self.save.drop_ask.take() {
            if let Some(ui) = self.ui() {
                let picker = ui.global::<crate::PlaylistPicker>();
                picker.set_duplicate(false);
                picker.set_open(false);
            }
            if decision != 0 {
                self.append_dropped(id, name, tracks, before, decision == 2);
            }
            return;
        }
        let Some(id) = self.save.pending.take() else {
            return;
        };
        if let Some(ui) = self.ui() {
            ui.global::<crate::PlaylistPicker>().set_duplicate(false);
        }
        if decision != 0 {
            self.picker_apply(id, decision);
        }
    }
    fn picker_apply(&mut self, id: i64, decision: i32) {
        let tracks = self.save.desktop_tracks.clone();
        let epoch = self.save.desktop_epoch;
        let Some(ui) = self.ui() else { return };
        let picker = ui.global::<crate::PlaylistPicker>();
        if picker.get_busy() {
            return;
        }
        picker.set_busy(true);
        self.store(move |st| {
            // Önceki durum, yazma ve sonraki durum depoda tek yazma işleminde: geçmiş adımı
            // başka cihazın eşzamanlı değişikliğini içermez, geri alma onu silmez.
            let result = (|| -> anyhow::Result<PickerResult> {
                let (before, after) = if decision == 3 {
                    let change = st.remove_tracks_from_playlist(id, &tracks)?;
                    (change.before, change.after)
                } else {
                    let mode = match decision {
                        4 => AddMode::RefuseDuplicates,
                        2 => AddMode::OnlyNew,
                        _ => AddMode::All,
                    };
                    let change = st.add_to_playlist_checked(id, &tracks, mode)?;
                    if let AddOutcome::Duplicates { has_new } = change.value {
                        return Ok(PickerResult::Duplicate(has_new));
                    }
                    (change.before, change.after)
                };
                Ok(PickerResult::Applied(ListEdit { id, before, after }))
            })();
            post_pages(move |p| match result {
                Ok(PickerResult::Duplicate(has_new)) => {
                    if p.save.desktop_epoch == epoch
                        && let Some(ui) = p.ui()
                    {
                        let picker = ui.global::<crate::PlaylistPicker>();
                        if picker.get_open() {
                            p.save.pending = Some(id);
                            picker.set_duplicate(true);
                            picker.set_has_new(has_new);
                        }
                        picker.set_busy(false);
                    }
                }
                Ok(PickerResult::Applied(edit)) => {
                    p.save.history.record(edit);
                    p.refresh_playlist_after_edit(id);
                    if p.save.desktop_epoch == epoch {
                        p.save.toggle_existing = true;
                        p.refresh_picker();
                    }
                }
                Err(e) => {
                    warn(format!("liste işlemi: {e:#}"));
                    toast(t("Listeye eklenemedi"));
                    if p.save.desktop_epoch == epoch {
                        p.refresh_picker();
                    }
                }
            });
        });
    }
    pub(super) fn picker_new(&mut self) {
        self.new_playlist_dialog(self.save.desktop_tracks.clone());
    }
    pub(super) fn record_list_edit(
        &mut self,
        id: i64,
        before: Vec<flowy_store::PlaylistEntry>,
        after: Vec<flowy_store::PlaylistEntry>,
    ) {
        if before != after {
            self.save.history.record(ListEdit { id, before, after });
        }
    }
    pub(super) fn list_history(&mut self, redo: bool) {
        if self.save.history_busy {
            return;
        }
        let Some(edit) = self.save.history.take(redo) else {
            return;
        };
        self.save.history_busy = true;
        self.store(move |st| {
            let (expected, wanted) = if redo {
                (&edit.before, &edit.after)
            } else {
                (&edit.after, &edit.before)
            };
            let result = st.replace_playlist_entries_checked(edit.id, expected, wanted);
            post_pages(move |p| {
                p.save.history_busy = false;
                let id = edit.id;
                p.save.history.complete(edit, redo, result.is_ok());
                if let Err(e) = &result {
                    super::list_edit_toast(e, t("Liste sıralaması kaydedilemedi"));
                }
                p.refresh_playlist_after_edit(id);
            });
        });
    }
}
enum PickerResult {
    Duplicate(bool),
    Applied(ListEdit),
}

#[cfg(test)]
mod tests {
    use super::*;
    fn edit(id: i64) -> ListEdit {
        ListEdit {
            id,
            before: vec![],
            after: vec![],
        }
    }
    #[test]
    fn undo_redo_stack_preserves_order_and_clears_redo() {
        let mut h = EditHistory::default();
        h.record(edit(1));
        h.record(edit(2));
        let e = h.take(false).unwrap();
        assert_eq!(e.id, 2);
        h.complete(e, false, true);
        let e = h.take(true).unwrap();
        assert_eq!(e.id, 2);
        h.complete(e, true, true);
        let e = h.take(false).unwrap();
        h.complete(e, false, true);
        h.record(edit(3));
        assert!(h.take(true).is_none());
        assert_eq!(h.take(false).unwrap().id, 3);
        assert_eq!(h.take(false).unwrap().id, 1);
    }
    #[test]
    fn picker_filters_turkish_and_whitespace() {
        assert!(picker_matches("İkinci Liste", "  iki "));
        assert!(picker_matches("IŞIK", "ışık"));
        assert!(!picker_matches("Rock", "caz"));
        assert!(picker_matches("Rock", ""));
    }
    #[test]
    fn duplicate_detection_uses_provider_and_id() {
        let track = |id: &str, provider: &str| Track {
            provider: provider.into(),
            id: id.into(),
            title: id.into(),
            artists: vec![],
            album: None,
            duration_ms: None,
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        };
        let a = track("a", "ytmusic");
        let b = track("a", "local");
        let c = track("c", "ytmusic");
        assert_eq!(
            new_tracks(std::slice::from_ref(&a), &[a.clone(), b.clone(), c.clone()]),
            [b, c]
        );
    }

    /// Kaydet sayfasının Beğenilenler sayısı kitaplıktakiyle aynı kaynaktan gelir (telefonun
    /// kendi beğenileri değil, bilgisayarlarla birleşik sayı).
    #[test]
    fn the_liked_row_uses_the_merged_count_like_the_library() {
        let src = include_str!("save_ctl.rs");
        let prod = &src[..src.find("#[cfg(test)]").unwrap()];
        assert!(prod.contains("liked_count_ui(st)"));
        assert!(!prod.contains("st.liked_count()"));
    }

    /// Kalp ve sayı tahmin edilmez; satır işlemleri arka planda, satır başına son dokunuş kazanır.
    #[test]
    fn the_sheet_reads_true_state_and_applies_only_the_last_tap_per_row() {
        let src = include_str!("save_ctl.rs");
        let prod = &src[..src.find("#[cfg(test)]").unwrap()];
        assert!(!prod.contains("liked_shown + 1"));
        assert!(!prod.contains("data.contains = !data.contains;\n            // Sayı"));
        assert!(prod.contains("fn save_heart_changed") && prod.contains("fn save_liked_count"));
        assert!(prod.contains("self.save_is_latest("));
        // Bilgisayar listesi yazımı arayüz iş parçacığında değil, `store` işçisinde yapılır.
        let ui_part = &prod[prod.find("fn save_toggle_account").unwrap()
            ..prod.find("self.store(move |_|").unwrap()];
        assert!(!ui_part.contains("toggle_song("));
    }
}
