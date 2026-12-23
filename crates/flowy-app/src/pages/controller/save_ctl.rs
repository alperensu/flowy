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
    desktop_epoch: u64,
    toggle_existing: bool,
    history: EditHistory,
    history_busy: bool,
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
        if let Some(track) = self.lists.get(list).and_then(|v| v.get(index)).cloned() {
            self.save_open(track);
        }
    }

    fn save_open(&mut self, track: Track) {
        self.save.epoch += 1;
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
                    (p.id, p.name, p.track_count as usize, has)
                })
                .collect::<Vec<_>>();
            // Eşleşmiş bilgisayarın listeleri: düzenleme açıksa seçilebilir, değilse gri + ipucu.
            let account = crate::pages::devices::service()
                .map(|s| {
                    crate::account_edit::account_pick(
                        s.receiver().store(),
                        std::slice::from_ref(&pick_track),
                    )
                })
                .unwrap_or_default();
            post_pages(move |p| p.save_show(epoch, liked_count, lists, account));
        });
    }

    fn save_show(
        &mut self,
        epoch: u64,
        liked_count: usize,
        lists: Vec<(i64, String, usize, bool)>,
        account: crate::account_edit::AccountPick,
    ) {
        if epoch != self.save.epoch {
            return;
        }
        let Some(ui) = self.ui() else { return };
        // "+" beğeniyi bu sayfadan önce istedi. Telefonda bekleyen istek kalpte görünür ve
        // yazılamazsa geri döner; masaüstünde komutun sonucu beklenmez.
        let contains = !crate::account_edit::likes_use_account()
            || self
                .save
                .track
                .as_ref()
                .is_some_and(|t| self.is_hearted(&track_key(t)));
        let mut rows = vec![SaveRow {
            name: t("Beğenilen şarkılar").into(),
            detail: tn("{n} şarkı", liked_count).into(),
            kind: 0,
            contains,
        }];
        self.save.lists.clear();
        for (id, name, count, has) in lists {
            self.save.lists.push(id);
            rows.push(SaveRow {
                name: name.into(),
                detail: tn("{n} şarkı", count).into(),
                kind: 1,
                contains: has,
            });
        }
        rows.extend(account.rows.iter().map(account_save_row));
        self.save.account = account.rows;
        self.save.rows.set_vec(rows);
        let s = ui.global::<SaveSheet>();
        s.set_hint(crate::pages::ui_text(&account.hint));
        s.set_rows(ModelRc::from(self.save.rows.clone()));
        s.set_open(true);
    }

    /// Telefonda açık sayfanın Beğenilenler satırı kalbi izler (`key`: yalnız o şarkı değişti).
    pub(super) fn save_heart_changed(&mut self, key: Option<&str>) {
        if !cfg!(target_os = "android") {
            return;
        }
        let Some(track) = self.save.track.as_ref().map(track_key) else {
            return;
        };
        if key.is_some_and(|k| k != track) {
            return;
        }
        let contains = self.is_hearted(&track);
        if let Some(mut data) = self.save.rows.row_data(0)
            && data.contains != contains
        {
            data.contains = contains;
            self.save.rows.set_row_data(0, data);
        }
    }

    /// Açık sayfadaki Beğenilenler sayısını yeniden okur.
    pub(super) fn save_liked_count(&mut self) {
        if self.save.track.is_none() {
            return;
        }
        let epoch = self.save.epoch;
        self.store(move |st| {
            let n = crate::pages::library::liked_count_ui(st).unwrap_or(0);
            post_pages(move |p| {
                if epoch == p.save.epoch
                    && let Some(mut data) = p.save.rows.row_data(0)
                {
                    data.detail = tn("{n} şarkı", n).into();
                    p.save.rows.set_row_data(0, data);
                }
            });
        });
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
                return;
            }
            if !self.try_send(cmd) {
                return;
            }
            data.contains = !data.contains;
            self.save.rows.set_row_data(0, data);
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
        self.store(move |st| {
            let result = if add {
                st.add_to_playlist(id, std::slice::from_ref(&track))
            } else {
                // Okuma ve silme tek yazma işleminde: arada taşınan satırlar karışmaz.
                st.remove_tracks_from_playlist(id, std::slice::from_ref(&track))
                    .map(|_| ())
            };
            let count = st.playlist_tracks(id).map(|v| v.len()).unwrap_or(0);
            post_pages(move |p| {
                p.save_applied(epoch, id, name, add, result.is_ok(), count, result)
            });
        });
    }

    /// Bilgisayardaki bir liste satırına dokunuldu. Gri satır yalnız nedenini söyler; seçilebilir
    /// satır şarkıyı hesabın listesine ekler (kalıcı giden kutusu, `account_edit`).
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
        if item.contains {
            toast(t("Bazı şarkılar bu çalma listesinde zaten var."));
            return;
        }
        // Yazma kilidi arayüz iş parçacığında beklenmez; satır hemen işaretlenir, yazılamazsa
        // geri döner.
        data.contains = true;
        self.save.rows.set_row_data(row, data);
        if let Some(a) = self.save.account.get_mut(idx) {
            a.contains = true;
        }
        let epoch = self.save.epoch;
        self.store(move |st| {
            let done = crate::account_edit::add_to_playlist(
                st,
                &item.host_id,
                &item.id,
                std::slice::from_ref(&track),
            );
            post_pages(move |p| p.save_account_added(epoch, (row, idx), &item, done));
        });
    }

    fn save_account_added(
        &mut self,
        epoch: u64,
        (row, idx): (usize, usize),
        item: &crate::account_edit::AccountPickRow,
        done: Result<usize, String>,
    ) {
        if epoch == self.save.epoch
            && let Some(mut data) = self.save.rows.row_data(row)
        {
            data.contains = done.is_ok();
            if done.is_ok() {
                data.detail = tn("{n} şarkı", item.count as usize + 1).into();
            }
            self.save.rows.set_row_data(row, data);
            if let Some(a) = self.save.account.get_mut(idx) {
                a.contains = done.is_ok();
                a.count = item.count + u32::from(done.is_ok());
            }
        }
        match done {
            Ok(_) => {
                toast_owned(tf("“{name}” listesine eklendi", &[("name", &item.name)]));
                self.lan_changed();
            }
            Err(msg) => toast_owned(msg),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn save_applied(
        &mut self,
        epoch: u64,
        id: i64,
        name: String,
        add: bool,
        ok: bool,
        count: usize,
        result: anyhow::Result<()>,
    ) {
        if let Err(e) = &result {
            warn(format!("kaydet sayfası liste işlemi: {e:#}"));
        }
        if epoch == self.save.epoch
            && let Some(pos) = self.save.lists.iter().position(|l| *l == id)
            && let Some(mut data) = self.save.rows.row_data(pos + 1)
        {
            if ok {
                data.detail = tn("{n} şarkı", count).into();
            } else {
                data.contains = !add;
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
fn account_save_row(a: &crate::account_edit::AccountPickRow) -> SaveRow {
    let placeholder = a.id.is_empty();
    SaveRow {
        name: if placeholder {
            a.name.as_str().into()
        } else {
            crate::account_edit::row_label(a).into()
        },
        detail: if placeholder {
            "".into()
        } else {
            tn("{n} şarkı", a.count as usize).into()
        },
        kind: if a.enabled { 2 } else { 3 },
        contains: a.contains,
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

fn new_tracks(existing: &[Track], tracks: &[Track]) -> Vec<Track> {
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
    pub(super) fn picker_decide(&mut self, decision: i32) {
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
}
