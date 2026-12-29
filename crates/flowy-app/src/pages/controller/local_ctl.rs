//! Yerel müzik: Kitaplık sayfası ("Yerel müzik"), kayıp dosya işaretleri ve aramadaki yerel
//! sonuçlar. Dosya yolları hiç buraya gelmez; yalnız kimlik, başlık ve etiketler.

use std::cmp::Ordering;
use std::collections::HashSet;

use flowy_plugin_api::Track;
use flowy_store::LocalListRow;
use slint::ComponentHandle;

use super::{PagesCtl, local_vm, post_pages, toast, vec_model, warn};
use crate::i18n::{t, tn};
use crate::pages::library::sort_key;
use crate::pages::{Page, track_row};
use crate::{DetailState, SearchState, TrackRow};

/// En çok bu kadar yerel sonuç aramada gösterilir.
pub(super) const LOCAL_SEARCH_LIMIT: usize = 100;
/// Aramadaki yerel sonuç sekmesinin dizini.
pub(super) const LOCAL_TAB: i32 = 4;

/// Kitaplık sayfasının sıralama alanları (arayüzdeki çip sırası).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LibSort {
    Added,
    Title,
    Artist,
    Album,
}

impl LibSort {
    pub(super) fn from_index(i: i32) -> LibSort {
        match i {
            1 => LibSort::Title,
            2 => LibSort::Artist,
            3 => LibSort::Album,
            _ => LibSort::Added,
        }
    }
}

/// Açık "Yerel müzik" sayfasının verisi.
pub(super) struct LocalLibView {
    pub rows: Vec<LocalListRow>,
    pub field: i32,
    pub descending: bool,
}

impl Default for LocalLibView {
    fn default() -> Self {
        // En son eklenen başta.
        LocalLibView {
            rows: Vec::new(),
            field: 0,
            descending: true,
        }
    }
}

/// Satırları seçilen alana göre sıralar. Eklenme sırasında `descending`: en yeni başta.
/// Diğer alanlarda `descending` Z→A; eşitlikte başlığa, sonra eklenme sırasına bakılır.
pub(super) fn sort_rows(rows: &mut [LocalListRow], field: LibSort, descending: bool) {
    let key = |r: &LocalListRow| -> (Vec<u32>, Vec<u32>) {
        let rec = &r.record;
        let primary = match field {
            LibSort::Title | LibSort::Added => sort_key(&rec.title),
            LibSort::Artist => sort_key(&rec.artists.join(", ")),
            LibSort::Album => sort_key(rec.album.as_deref().unwrap_or("")),
        };
        (primary, sort_key(&rec.title))
    };
    match field {
        LibSort::Added => rows.sort_by(|a, b| {
            let o = b.added_at.cmp(&a.added_at);
            if descending { o } else { o.reverse() }
        }),
        _ => rows.sort_by(|a, b| {
            let o = key(a).cmp(&key(b));
            // Boş değerler (albümsüz parça) hep sonda.
            let empty = |r: &LocalListRow| match field {
                LibSort::Artist => r.record.artists.is_empty(),
                LibSort::Album => r.record.album.as_deref().is_none_or(str::is_empty),
                _ => false,
            };
            match (empty(a), empty(b)) {
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                _ if descending => o.reverse(),
                _ => o,
            }
        }),
    }
}

impl PagesCtl {
    /// Kayıp (bulunamayan) yerel dosya kimliklerini yeniler.
    pub(super) fn refresh_local_missing(&self) {
        self.store(|st| {
            let ids = crate::pages::local_music::missing_ids(st);
            post_pages(move |p| p.set_local_missing(ids));
        });
    }

    fn set_local_missing(&mut self, ids: HashSet<String>) {
        if ids == self.local_missing {
            return;
        }
        self.local_missing = ids;
        // Açık listelerdeki satırlar yeniden işaretlenir.
        if let Some(ui) = self.ui() {
            let upd = |m: slint::ModelRc<TrackRow>, list: &str| {
                use slint::Model;
                let Some(tracks) = self.lists.get(list) else {
                    return;
                };
                for (i, t) in tracks.iter().enumerate().take(m.row_count()) {
                    let Some(mut r) = m.row_data(i) else { continue };
                    let miss = self.is_unavailable(t);
                    if r.unavailable != miss {
                        r.unavailable = miss;
                        m.set_row_data(i, r);
                    }
                }
            };
            upd(ui.global::<DetailState>().get_tracks(), "detail");
            upd(ui.global::<SearchState>().get_tracks(), "search");
            upd(
                ui.global::<SearchState>().get_local_tracks(),
                "search-local",
            );
        }
    }

    pub(super) fn is_unavailable(&self, t: &Track) -> bool {
        flowy_core::is_local(t) && self.local_missing.contains(&t.id)
    }

    /// Yeni kurulan satırlara "bulunamadı" işaretini yazar.
    pub(super) fn mark_unavailable(&self, rows: &mut [TrackRow], tracks: &[Track]) {
        if self.local_missing.is_empty() {
            return;
        }
        for (r, t) in rows.iter_mut().zip(tracks) {
            r.unavailable = self.is_unavailable(t);
        }
    }

    pub(super) fn explain_unavailable(&self) {
        toast(t(
            "Dosya bulunamadı: taşınmış, silinmiş ya da sürücüsü bağlı değil. Ayarlar > Kitaplık > Yerel dosyalar'dan yeniden tarayabilirsin.",
        ));
    }

    // --- "Yerel müzik" sayfası ---

    pub(super) fn load_local_library(&mut self, seq: u64) {
        self.store(move |st| {
            let rows = st.local_all_tracks();
            let missing = crate::pages::local_music::missing_ids(st);
            post_pages(move |p| match rows {
                Ok(rows) if seq == p.route_gen => {
                    p.local_missing = missing;
                    let view = p.local_lib.get_or_insert_with(Default::default);
                    view.rows = rows;
                    p.show_local_library();
                }
                Ok(_) => {}
                Err(e) => p.detail_failed(seq, &format!("{e:#}")),
            });
        });
    }

    fn show_local_library(&mut self) {
        let Some(ui) = self.ui() else { return };
        let Some(view) = self.local_lib.as_mut() else {
            return;
        };
        sort_rows(
            &mut view.rows,
            LibSort::from_index(view.field),
            view.descending,
        );
        let d = ui.global::<DetailState>();
        d.set_sort_field(view.field);
        d.set_sort_descending(view.descending);
        let missing = view.rows.iter().filter(|r| !r.record.available).count();
        let tracks: Vec<Track> = view.rows.iter().map(|r| r.record.to_track()).collect();
        let total = tracks.len();
        let mut vm = local_vm(t("Kitaplık"), t("Yerel müzik"), tracks);
        // Yerel kapaklar mozaik olarak birleştirilmez: başlıkta klasör simgesi görünür.
        vm.art_url = String::new();
        vm.meta = if missing == 0 {
            tn("{n} şarkı", total)
        } else {
            format!(
                "{} · {}",
                tn("{n} şarkı", total - missing),
                tn("{n} dosya bulunamadı", missing)
            )
        };
        let id = self.route.1.clone();
        self.show_detail(Page::Playlist, &id, vm);
    }

    /// Sıralama çipleri: sıra bellekte yeniden kurulur, kayda gerek yok.
    pub(super) fn change_local_library_sort(&mut self, index: i32, descending: bool) {
        // Sayfa gösterilemediyse geç gelen seçim eski satırları geri getirmez.
        if !self.detail_is_shown(self.route.0, &self.route.1) {
            return;
        }
        let Some(view) = self.local_lib.as_mut() else {
            return;
        };
        let field = index.clamp(0, 3);
        // Alan değişince doğal yön: son eklenen için yeni başta, diğerleri A→Z.
        view.descending = if field == view.field {
            descending
        } else {
            field == 0
        };
        view.field = field;
        self.detail_shown = None;
        self.show_local_library();
    }

    /// Tarama, kaldırma ya da izleme sonrası: Kitaplık kartı, açık sayfa ve arama yenilenir.
    pub fn local_library_changed(&mut self) {
        self.refresh_local_missing();
        if self.route.0 == Page::Library {
            let id = self.route.1.clone();
            self.load_library(&id);
        }
        if self.route.0 == Page::Playlist
            && matches!(
                crate::pages::PlaylistRoute::parse(&self.route.1),
                Some(crate::pages::PlaylistRoute::LocalLibrary)
            )
        {
            self.reload_detail();
        }
        if let Some(ui) = self.ui() {
            let q = ui.global::<SearchState>().get_result_query().to_string();
            if !q.is_empty() && ui.global::<SearchState>().get_status() != 0 {
                self.search_local(&q);
            }
        }
        // Kenar çubuğu ve Kitaplık sayısı: kısa bir yenileme yeter.
        self.reload_library_and_sidebar();
    }

    // --- Arama ---

    /// Yerel kitaplıkta arar (depo iş parçacığında, YouTube araması beklenmez). Eski sorguya
    /// ait geç gelen sonuç yeni sonucun üstüne yazılmaz.
    pub(super) fn search_local(&mut self, q: &str) {
        self.local_search_gen += 1;
        let seq = self.local_search_gen;
        let q = q.to_string();
        self.store(move |st| {
            let found = st.local_search(&q, LOCAL_SEARCH_LIMIT);
            let missing = crate::pages::local_music::missing_ids(st);
            post_pages(move |p| p.local_search_done(seq, &q, found, missing));
        });
    }

    /// Yeni arama başlarken önceki yerel sonuçlar silinir.
    pub(super) fn clear_local_search(&mut self) {
        // Süren eski aramanın sonucu da geçersiz olsun.
        self.local_search_gen += 1;
        self.lists.remove("search-local");
        let Some(ui) = self.ui() else { return };
        let s = ui.global::<SearchState>();
        s.set_local_count(0);
        s.set_local_tracks(vec_model(Vec::new()));
        if s.get_tab() == LOCAL_TAB {
            s.set_tab(0);
        }
    }

    fn local_search_done(
        &mut self,
        seq: u64,
        q: &str,
        found: anyhow::Result<Vec<flowy_store::LocalTrackRecord>>,
        missing: HashSet<String>,
    ) {
        if seq != self.local_search_gen {
            return;
        }
        let Some(ui) = self.ui() else { return };
        let s = ui.global::<SearchState>();
        // Kullanıcı bu arada başka bir sorguya geçtiyse yok say.
        if s.get_result_query() != q {
            return;
        }
        let records = match found {
            Ok(r) => r,
            Err(e) => {
                warn(format!("yerel arama başarısız: {e:#}"));
                return;
            }
        };
        self.local_missing = missing;
        let tracks: Vec<Track> = records.iter().map(|r| r.to_track()).collect();
        let mut rows: Vec<TrackRow> = tracks
            .iter()
            .enumerate()
            .map(|(i, t)| track_row(t, i + 1, self.liked.contains(&flowy_core::track_key(t))))
            .collect();
        self.decorate_rows(&mut rows);
        self.mark_unavailable(&mut rows, &tracks);
        let n = rows.len();
        self.lists.insert("search-local", tracks);
        s.set_local_count(n as i32);
        s.set_local_tracks(vec_model(rows));
        self.adopt_local_results();
    }

    /// YouTube sonucu boş ya da hatalıysa ama yerel sonuç varsa sayfa yerel sekmeyi açar.
    pub(super) fn adopt_local_results(&mut self) {
        let Some(ui) = self.ui() else { return };
        let s = ui.global::<SearchState>();
        let n = s.get_local_count();
        if n == 0 {
            if s.get_tab() == LOCAL_TAB {
                s.set_tab(0);
            }
            return;
        }
        let status = s.get_status();
        if matches!(status, 3 | 4) {
            s.set_tab(LOCAL_TAB);
            s.set_status(2);
            // Ağ yanıt vermediyse liste sonunda yeniden denenebilir.
            self.search_failed |= status == 4;
            s.set_more_status(if status == 4 { 3 } else { 0 });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flowy_store::LocalTrackRecord;

    fn row(
        id: &str,
        title: &str,
        artist: &str,
        album: Option<&str>,
        added_at: i64,
    ) -> LocalListRow {
        LocalListRow {
            record: LocalTrackRecord {
                id: id.into(),
                root_id: "r".into(),
                rel_path: format!("{id}.mp3"),
                size_bytes: 1,
                mtime_ms: 0,
                container: "mp3".into(),
                duration_ms: Some(1000),
                title: title.into(),
                artists: if artist.is_empty() {
                    vec![]
                } else {
                    vec![artist.into()]
                },
                album: album.map(Into::into),
                album_artist: None,
                disc_no: None,
                track_no: None,
                year: None,
                tag_sig: String::new(),
                cover_key: None,
                native_file_key: None,
                available: true,
            },
            added_at,
        }
    }

    fn ids(rows: &[LocalListRow]) -> Vec<&str> {
        rows.iter().map(|r| r.record.id.as_str()).collect()
    }

    fn sample() -> Vec<LocalListRow> {
        vec![
            row("a", "Zeybek", "Ömer", Some("Beta"), 10),
            row("b", "Çiçek", "Ayşe", Some("Alfa"), 30),
            row("c", "Ilık", "Zeki", None, 20),
            row("d", "Şiir", "", Some("Gama"), 40),
        ]
    }

    #[test]
    fn recently_added_sorts_newest_first_and_flips() {
        let mut rows = sample();
        sort_rows(&mut rows, LibSort::Added, true);
        assert_eq!(ids(&rows), ["d", "b", "c", "a"]);
        sort_rows(&mut rows, LibSort::Added, false);
        assert_eq!(ids(&rows), ["a", "c", "b", "d"]);
    }

    #[test]
    fn title_sort_follows_the_turkish_alphabet() {
        let mut rows = sample();
        // ç < ı < ş < z: Çiçek, Ilık, Şiir, Zeybek.
        sort_rows(&mut rows, LibSort::Title, false);
        assert_eq!(ids(&rows), ["b", "c", "d", "a"]);
        sort_rows(&mut rows, LibSort::Title, true);
        assert_eq!(ids(&rows), ["a", "d", "c", "b"]);
    }

    #[test]
    fn missing_artist_or_album_always_sorts_last() {
        let mut rows = sample();
        sort_rows(&mut rows, LibSort::Artist, false);
        assert_eq!(ids(&rows), ["b", "a", "c", "d"]);
        sort_rows(&mut rows, LibSort::Artist, true);
        assert_eq!(*ids(&rows).last().unwrap(), "d");
        sort_rows(&mut rows, LibSort::Album, false);
        assert_eq!(ids(&rows), ["b", "a", "d", "c"]);
        sort_rows(&mut rows, LibSort::Album, true);
        assert_eq!(*ids(&rows).last().unwrap(), "c");
    }
}
