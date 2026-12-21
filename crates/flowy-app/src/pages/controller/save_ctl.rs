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
use flowy_store::LibrarySort;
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
        // "+" önce beğeniyi gönderir; sonucu beklemeden sayfa beğenilmiş gösterir.
        self.save.track = Some(track);
        self.store(move |st| {
            let liked_count = st.liked_count().unwrap_or(0);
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
            post_pages(move |p| p.save_show(epoch, liked_count, lists));
        });
    }

    fn save_show(
        &mut self,
        epoch: u64,
        liked_count: usize,
        lists: Vec<(i64, String, usize, bool)>,
    ) {
        if epoch != self.save.epoch {
            return;
        }
        let Some(ui) = self.ui() else { return };
        let mut rows = vec![SaveRow {
            name: t("Beğenilen şarkılar").into(),
            detail: tn("{n} şarkı", liked_count).into(),
            kind: 0,
            contains: true,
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
        self.save.rows.set_vec(rows);
        let s = ui.global::<SaveSheet>();
        s.set_rows(ModelRc::from(self.save.rows.clone()));
        s.set_open(true);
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
        let Some(id) = self.save.lists.get(i - 1).copied() else {
            return;
        };
        let add = !data.contains;
        let name = data.name.to_string();
        data.contains = add;
        self.save.rows.set_row_data(i, data);
        let key = track_key(&track);
        let epoch = self.save.epoch;
        self.store(move |st| {
            let result = if add {
                st.add_to_playlist(id, std::slice::from_ref(&track))
            } else {
                st.playlist_entries(id).and_then(|entries| {
                    let positions: Vec<i64> = entries
                        .iter()
                        .filter(|e| track_key(&e.track) == key)
                        .map(|e| e.position)
                        .collect();
                    if positions.is_empty() {
                        Ok(())
                    } else {
                        st.remove_playlist_entries(id, &positions, None).map(|_| ())
                    }
                })
            };
            let count = st.playlist_tracks(id).map(|v| v.len()).unwrap_or(0);
            post_pages(move |p| {
                p.save_applied(epoch, id, name, add, result.is_ok(), count, result)
            });
        });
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
            let result = (|| -> anyhow::Result<PickerResult> {
                let before = st.playlist_entries(id)?;
                let existing = before.iter().map(|e| e.track.clone()).collect::<Vec<_>>();
                let new = new_tracks(&existing, &tracks);
                if decision == 4 && new.len() < tracks.len() {
                    return Ok(PickerResult::Duplicate(!new.is_empty()));
                }
                if decision == 3 {
                    let keys: std::collections::HashSet<_> = tracks.iter().map(track_key).collect();
                    let positions = before
                        .iter()
                        .filter(|e| keys.contains(&track_key(&e.track)))
                        .map(|e| e.position)
                        .collect::<Vec<_>>();
                    if !positions.is_empty() {
                        st.remove_playlist_entries(id, &positions, None)?;
                    }
                } else {
                    st.add_to_playlist(id, if decision == 2 { &new } else { &tracks })?;
                }
                let after = st.playlist_entries(id)?;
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
                if result.is_ok() {
                    p.refresh_playlist_after_edit(id);
                } else {
                    toast(t("Liste sıralaması kaydedilemedi"));
                }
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
