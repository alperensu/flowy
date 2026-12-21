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
