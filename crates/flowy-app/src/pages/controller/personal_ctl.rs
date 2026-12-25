//! Kişisel şarkı verisi: puan, not ve etiketler. Bellekteki kopya (`PagesCtl::personal`) her
//! yazmadan sonra Store'dan yenilenir; satırlar, çalan şarkı, Ayarlar > Kitaplık ve Kitaplık >
//! Etiketler süzgeci o kopyadan çizilir. Menü girişleri ve metinler saf işlevlerde
//! (`pages::personal`).
//!
//! Kural (controller.rs): burada `with_shell` çağrılmaz.

use std::collections::HashMap;

use flowy_core::track_key;
use flowy_plugin_api::Track;
use flowy_store::{
    MAX_NOTE_CHARS, MAX_TAG_CHARS, MAX_TAGS_PER_TRACK, Store, TagCount, TrackPersonal, clean_note,
    clean_tag, tag_key,
};
use slint::{ComponentHandle, Model, ModelRc, SharedString};

use super::{DialogCtx, PagesCtl, post_pages, toast, toast_owned, vec_model};
use crate::i18n::{t, tf};
use crate::pages::personal::{self, RATE_BASE, TAG_BASE, TAG_NEW, tag_suggestions};
use crate::pages::track_row;
use crate::{
    DetailState, LibraryState, NowState, Page, SearchState, SettingsState, TagRow, TrackRow, warn,
};

/// Kitaplık > Etiketler süzgecinin filtre kodu (`LibraryState.filter`).
pub(super) const TAG_FILTER: i32 = 5;

fn tag_rows(counts: &[TagCount], selected: &[String]) -> Vec<TagRow> {
    let chosen: Vec<String> = selected.iter().map(|t| tag_key(t)).collect();
    counts
        .iter()
        .map(|c| TagRow {
            label: crate::pages::ui_text(&c.label),
            count: i32::try_from(c.count).unwrap_or(i32::MAX),
            selected: chosen.contains(&tag_key(&c.label)),
        })
        .collect()
}

impl PagesCtl {
    // --- Okuma ve yenileme ---

    /// Store'dan bütün kişisel veriyi okur ve arayüze yansıtır.
    pub(super) fn load_personal(&self) {
        self.store(|st| {
            let (all, tags) = read_personal(st);
            post_pages(move |p| p.apply_personal(all, tags));
        });
    }

    /// Bir yazma işi: önce `job`, sonra (başarılı ya da değil) güncel veri okunup yansıtılır.
    /// Başarıda `done` toast olur; hata günlüğe yazılır, kullanıcıya genel bir ileti gider.
    fn personal_write(
        &self,
        job: impl FnOnce(&Store) -> anyhow::Result<()> + Send + 'static,
        done: Option<String>,
    ) {
        self.store(move |st| {
            let res = job(st);
            let (all, tags) = read_personal(st);
            post_pages(move |p| p.apply_personal(all, tags));
            match res {
                Ok(()) => {
                    if let Some(m) = done {
                        toast_owned(m);
                    }
                }
                Err(e) => {
                    warn(format!("kişisel veri yazılamadı: {e:#}"));
                    toast_owned(personal_error(&e));
                }
            }
        });
    }

    pub(super) fn apply_personal(
        &mut self,
        all: HashMap<String, TrackPersonal>,
        tags: Vec<TagCount>,
    ) {
        self.personal = all;
        self.tag_counts = tags;
        // Artık kullanılmayan etiket süzgeçte kalmaz.
        let counts = &self.tag_counts;
        self.tag_filter
            .retain(|f| counts.iter().any(|c| tag_key(&c.label) == tag_key(f)));
        self.restamp_personal();
    }

    /// Satırın puanı ve not ipucu (`TrackRow.rating`, `TrackRow.note`).
    fn personal_fields(&self, key: &str) -> (i32, SharedString) {
        let (rating, note) = personal::row_fields(self.personal.get(key));
        (rating, crate::pages::ui_text(&note))
    }

    /// Yeni kurulan satırlara puanı ve not ipucunu yazar (`decorate_rows` çağırır).
    pub(super) fn stamp_personal_rows(&self, rows: &mut [TrackRow]) {
        for r in rows {
            let (rating, note) = self.personal_fields(r.key.as_str());
            r.rating = rating;
            r.note = note;
        }
    }

    /// Açık modellerdeki değişmiş satırlar, çalan şarkının puanı, ayar listesi ve (açıksa)
    /// etiket süzgeci yeniden çizilir.
    fn restamp_personal(&mut self) {
        let Some(ui) = self.ui() else { return };
        let upd = |m: ModelRc<TrackRow>| {
            for i in 0..m.row_count() {
                let Some(mut r) = m.row_data(i) else { continue };
                let (rating, note) = self.personal_fields(r.key.as_str());
                if r.rating != rating || r.note != note {
                    r.rating = rating;
                    r.note = note;
                    m.set_row_data(i, r);
                }
            }
        };
        upd(ui.global::<SearchState>().get_tracks());
        upd(ui.global::<DetailState>().get_tracks());
        self.artist_track_models(&ui).into_iter().for_each(upd);
        upd(ui.global::<LibraryState>().get_tag_tracks());
        upd(ui.global::<LibraryState>().get_offline_tracks());
        self.stamp_now_rating();
        ui.global::<SettingsState>()
            .set_tag_rows(vec_model(tag_rows(&self.tag_counts, &[])));
        if self.tag_view_open() {
            self.load_tag_view();
        }
    }

    /// Çalan şarkının puanı (`NowState.rating`).
    pub(super) fn stamp_now_rating(&self) {
        let Some(ui) = self.ui() else { return };
        let rating = self
            .personal
            .get(&self.now_key)
            .map_or(0, |p| i32::from(p.rating));
        ui.global::<NowState>().set_rating(rating);
    }

    // --- Menü ---

    /// Şarkı menüsündeki kişisel eylemler (puan, etiket). İşlendiyse `true`.
    pub(super) fn personal_menu_action(
        &mut self,
        track: &Track,
        tags: &[String],
        action: i32,
    ) -> bool {
        if (RATE_BASE..=RATE_BASE + 5).contains(&action) {
            let rating = u8::try_from(action - RATE_BASE).unwrap_or(0);
            self.rate_track(track.clone(), rating);
            return true;
        }
        if action == TAG_NEW {
            self.new_tag_dialog(track.clone());
            return true;
        }
        if action >= TAG_BASE
            && let Some(label) = usize::try_from(action - TAG_BASE)
                .ok()
                .and_then(|i| tags.get(i))
        {
            self.toggle_track_tag(track.clone(), label.clone());
            return true;
        }
        false
    }

    pub(super) fn rate_track(&mut self, track: Track, rating: u8) {
        let done = if rating == 0 {
            t("Puan kaldırıldı").to_string()
        } else {
            tf("{n} yıldız verildi", &[("n", &rating)])
        };
        self.personal_write(move |st| st.set_rating(&track, rating), Some(done));
    }

    /// Menüdeki etiketi şarkıda açar / kapatır.
    fn toggle_track_tag(&mut self, track: Track, label: String) {
        let key = tag_key(&label);
        let own = self
            .personal
            .get(&track_key(&track))
            .map(|p| p.tags.clone())
            .unwrap_or_default();
        let on = !own.iter().any(|t| tag_key(t) == key);
        if on && own.len() >= MAX_TAGS_PER_TRACK {
            toast(t("Bir şarkıya en çok 20 etiket eklenebilir"));
            return;
        }
        let done = if on {
            tf("“{tag}” etiketi eklendi", &[("tag", &label)])
        } else {
            tf("“{tag}” etiketi kaldırıldı", &[("tag", &label)])
        };
        self.personal_write(
            move |st| st.toggle_tag(&track, &label, on).map(|_| ()),
            Some(done),
        );
    }

    // --- İletişim kutuları ---

    pub(super) fn note_dialog(&mut self, track: Track) {
        let existing = self
            .personal
            .get(&track_key(&track))
            .map(|p| p.note.clone())
            .unwrap_or_default();
        let title = tf("Not: {title}", &[("title", &track.title)]);
        let body = tf(
            "Yalnız senin görebileceğin kısa bir not (en çok {max} karakter). Notu silmek için kutuyu boşalt.",
            &[("max", &MAX_NOTE_CHARS)],
        );
        self.open_dialog(
            DialogCtx::Note(track),
            &title,
            &body,
            true,
            &existing,
            t("Kaydet"),
            false,
        );
        if let Some(ui) = self.ui() {
            let d = ui.global::<crate::DialogState>();
            d.set_placeholder(t("Not").into());
        }
    }

    fn new_tag_dialog(&mut self, track: Track) {
        let own = self.own_tags(&track);
        if own.len() >= MAX_TAGS_PER_TRACK {
            toast(t("Bir şarkıya en çok 20 etiket eklenebilir"));
            return;
        }
        let body = tf(
            "En çok {max} karakter; büyük küçük harf fark etmez.",
            &[("max", &MAX_TAG_CHARS)],
        );
        let suggestions = tag_suggestions(&self.tag_counts, "", &own);
        self.open_dialog(
            DialogCtx::NewTag(track),
            t("Yeni etiket"),
            &body,
            true,
            "",
            t("Ekle"),
            false,
        );
        self.show_suggestions(suggestions, t("Etiket"));
    }

    fn own_tags(&self, track: &Track) -> Vec<String> {
        self.personal
            .get(&track_key(track))
            .map(|p| p.tags.clone())
            .unwrap_or_default()
    }

    /// Önerileri ve yer tutucuyu yazar (`open_dialog` onları sıfırladıktan sonra).
    fn show_suggestions(&self, suggestions: Vec<String>, placeholder: &str) {
        let Some(ui) = self.ui() else { return };
        let d = ui.global::<crate::DialogState>();
        d.set_placeholder(placeholder.into());
        d.set_suggestions(vec_model(
            suggestions
                .iter()
                .map(|s| SharedString::from(s.as_str()))
                .collect(),
        ));
    }

    /// Etiket kutusunda yazarken: var olan etiketlerden uyanlar önerilir.
    pub(super) fn dialog_edited(&mut self, text: &str) {
        let Some(DialogCtx::NewTag(track)) = &self.dialog else {
            return;
        };
        let own = self.own_tags(track);
        let suggestions = tag_suggestions(&self.tag_counts, text, &own);
        let Some(ui) = self.ui() else { return };
        ui.global::<crate::DialogState>().set_suggestions(vec_model(
            suggestions
                .iter()
                .map(|s| SharedString::from(s.as_str()))
                .collect(),
        ));
    }

    /// Kişisel veri iletişim kutularının onayı. İşlendiyse `true` (bağlam tüketildi); boş girişte
    /// kutu açık kalır ve bağlam geri konur.
    pub(super) fn personal_dialog_confirm(
        &mut self,
        ctx: DialogCtx,
        text: &str,
    ) -> Option<DialogCtx> {
        match ctx {
            DialogCtx::Note(track) => {
                self.dialog_close();
                let note = clean_note(text);
                let done = if note.is_empty() {
                    t("Not silindi")
                } else {
                    t("Not kaydedildi")
                }
                .to_string();
                self.personal_write(move |st| st.set_note(&track, &note).map(|_| ()), Some(done));
                None
            }
            DialogCtx::NewTag(track) => {
                let Some(label) = clean_tag(text) else {
                    // Boş etiket: kutu açık kalır.
                    return Some(DialogCtx::NewTag(track));
                };
                self.dialog_close();
                self.toggle_track_tag_new(track, label);
                None
            }
            DialogCtx::RenameTag(old) => {
                let Some(new) = clean_tag(text) else {
                    return Some(DialogCtx::RenameTag(old));
                };
                self.dialog_close();
                let old_key = tag_key(&old);
                for f in &mut self.tag_filter {
                    if tag_key(f) == old_key {
                        *f = new.clone();
                    }
                }
                let done = tf(
                    "“{old}” etiketi “{new}” oldu",
                    &[("old", &old), ("new", &new)],
                );
                self.personal_write(move |st| st.rename_tag(&old, &new).map(|_| ()), Some(done));
                None
            }
            DialogCtx::DeleteTag(tag) => {
                self.dialog_close();
                let done = tf("“{tag}” etiketi silindi", &[("tag", &tag)]);
                self.personal_write(move |st| st.delete_tag(&tag).map(|_| ()), Some(done));
                None
            }
            DialogCtx::ClearPersonal => {
                self.dialog_close();
                self.tag_filter.clear();
                self.personal_write(
                    |st| st.clear_personal(),
                    Some(t("Puan, not ve etiketler silindi").to_string()),
                );
                None
            }
            other => Some(other),
        }
    }

    /// Yazılan etiketi şarkıya ekler (var olan etiket yazılırsa zaten ekli sayılır).
    fn toggle_track_tag_new(&mut self, track: Track, label: String) {
        let key = tag_key(&label);
        let own = self.own_tags(&track);
        if own.iter().any(|t| tag_key(t) == key) {
            toast(t("Bu etiket şarkıda zaten var"));
            return;
        }
        if own.len() >= MAX_TAGS_PER_TRACK {
            toast(t("Bir şarkıya en çok 20 etiket eklenebilir"));
            return;
        }
        // Var olan bir etiketin yazımı korunur (büyük küçük harf tek yazım).
        let label = self
            .tag_counts
            .iter()
            .find(|c| tag_key(&c.label) == key)
            .map_or(label, |c| c.label.clone());
        let done = tf("“{tag}” etiketi eklendi", &[("tag", &label)]);
        self.personal_write(
            move |st| st.toggle_tag(&track, &label, true).map(|_| ()),
            Some(done),
        );
    }

    // --- Ayarlar > Kitaplık ---

    pub(super) fn rename_tag_dialog(&mut self, index: i32) {
        let Some(label) = self.tag_label(index) else {
            return;
        };
        self.open_dialog(
            DialogCtx::RenameTag(label.clone()),
            t("Etiketi yeniden adlandır"),
            t("Yeni ad, etiketin bulunduğu bütün şarkılarda değişir. Var olan bir etiketin adını verirsen ikisi birleşir."),
            true,
            &label,
            t("Yeniden adlandır"),
            false,
        );
        self.show_suggestions(Vec::new(), t("Etiket"));
    }

    pub(super) fn delete_tag_dialog(&mut self, index: i32) {
        let Some(label) = self.tag_label(index) else {
            return;
        };
        let count = self
            .tag_counts
            .iter()
            .find(|c| tag_key(&c.label) == tag_key(&label))
            .map_or(0, |c| c.count);
        let body = tf(
            "“{tag}” etiketi {n} şarkıdan kaldırılır. Şarkıların kendisi ve diğer etiketleri kalır.",
            &[("tag", &label), ("n", &count)],
        );
        self.open_dialog(
            DialogCtx::DeleteTag(label),
            t("Etiket silinsin mi?"),
            &body,
            false,
            "",
            t("Sil"),
            true,
        );
    }

    pub(super) fn clear_personal_dialog(&mut self) {
        self.open_dialog(
            DialogCtx::ClearPersonal,
            t("Puan, not ve etiketler silinsin mi?"),
            t("Bütün şarkılardaki puanlar, notlar ve etiketler silinir. Çalma listeleri, beğeniler ve geçmiş kalır. Bu geri alınamaz."),
            false,
            "",
            t("Hepsini sil"),
            true,
        );
    }

    fn tag_label(&self, index: i32) -> Option<String> {
        usize::try_from(index)
            .ok()
            .and_then(|i| self.tag_counts.get(i))
            .map(|c| c.label.clone())
    }

    // --- Kitaplık > Etiketler süzgeci ---

    fn tag_view_open(&self) -> bool {
        self.route.0 == Page::Library
            && self.lib_folder.is_none()
            && self
                .ui()
                .is_some_and(|ui| ui.global::<LibraryState>().get_filter() == TAG_FILTER)
    }

    /// Süzgeci çizer: çipler hemen, seçililerin hepsine sahip şarkılar Store'dan.
    pub(super) fn load_tag_view(&mut self) {
        let Some(ui) = self.ui() else { return };
        let l = ui.global::<LibraryState>();
        l.set_tags(vec_model(tag_rows(&self.tag_counts, &self.tag_filter)));
        if self.tag_counts.is_empty() || self.tag_filter.is_empty() {
            self.lists.remove("tags");
            l.set_tag_tracks(vec_model(Vec::new()));
            l.set_tag_status(if self.tag_counts.is_empty() { 3 } else { 4 });
            return;
        }
        let seq = self.route_gen;
        let selected = self.tag_filter.clone();
        self.store(move |st| {
            let tracks = st.tracks_with_tags(&selected).unwrap_or_else(|e| {
                warn(format!("etiket süzgeci okunamadı: {e:#}"));
                Vec::new()
            });
            post_pages(move |p| p.show_tag_tracks(seq, &selected, tracks));
        });
    }

    fn show_tag_tracks(&mut self, seq: u64, selected: &[String], tracks: Vec<Track>) {
        if seq != self.route_gen || self.tag_filter != selected {
            return;
        }
        let Some(ui) = self.ui() else { return };
        let mut rows: Vec<TrackRow> = tracks
            .iter()
            .enumerate()
            .map(|(i, t)| track_row(t, i + 1, self.liked.contains(&track_key(t))))
            .collect();
        self.decorate_rows(&mut rows);
        let empty = rows.is_empty();
        self.lists.insert("tags", tracks);
        let l = ui.global::<LibraryState>();
        if crate::pages::row_sync::sync_tracks(&l.get_tag_tracks(), rows.clone()).is_none() {
            l.set_tag_tracks(vec_model(rows));
        }
        l.set_tag_status(if empty { 5 } else { 1 });
    }

    pub(super) fn toggle_tag_filter(&mut self, index: i32) {
        let Some(label) = self.tag_label(index) else {
            return;
        };
        let key = tag_key(&label);
        if let Some(i) = self.tag_filter.iter().position(|f| tag_key(f) == key) {
            self.tag_filter.remove(i);
        } else {
            self.tag_filter.push(label);
        }
        self.load_tag_view();
    }

    pub(super) fn clear_tag_filter(&mut self) {
        self.tag_filter.clear();
        self.load_tag_view();
    }

    // --- "Bu liste zevkimi etkilemesin" ---

    /// Yerel listeyi zevk profilinden çıkarır / geri alır. Sonraki dinlemelerden başlar; geçmiş
    /// ve istatistikler her durumda yazılır.
    pub(super) fn set_taste_off(&mut self, playlist: i64, off: bool) {
        self.store(move |st| match st.set_playlist_taste_off(playlist, off) {
            Ok(()) => {
                post_pages(move |p| {
                    p.invalidate_home_taste();
                    p.show_taste_badge(playlist, off);
                });
                toast(if off {
                    t("Bu liste artık zevkini etkilemeyecek")
                } else {
                    t("Bu liste yeniden zevkini etkileyecek")
                });
            }
            Err(e) => {
                warn(format!("zevk ayarı yazılamadı: {e:#}"));
                toast(t("İşlem tamamlanamadı"));
            }
        });
    }

    /// Açık listenin başlığındaki rozeti ayarlar (başka listenin değişimi dokunmaz).
    fn show_taste_badge(&self, playlist: i64, off: bool) {
        if self.local_playlist_id() == Some(playlist)
            && let Some(ui) = self.ui()
        {
            ui.global::<DetailState>().set_taste_off(off);
        }
    }

    /// Yerel liste açılınca rozeti Store'dan okur.
    pub(super) fn refresh_taste_badge(&self, playlist: i64) {
        self.store(move |st| {
            let off = st.playlist_taste_off(playlist);
            post_pages(move |p| p.show_taste_badge(playlist, off));
        });
    }

    /// Ayarlar > Kitaplık: puanlar açılıp kapanınca arayüz yeniden çizilir (satırlar, çalan şarkı).
    pub(super) fn set_ratings_setting(&self, on: bool) {
        if let Some(ui) = self.ui() {
            ui.global::<SettingsState>().set_ratings(on);
        }
        self.persist(crate::keys::TRACK_RATINGS, on);
    }
}

fn read_personal(st: &Store) -> (HashMap<String, TrackPersonal>, Vec<TagCount>) {
    let all = st.personal_all().unwrap_or_else(|e| {
        warn(format!("kişisel veri okunamadı: {e:#}"));
        HashMap::new()
    });
    let tags = st.all_tags().unwrap_or_default();
    (all, tags)
}

fn personal_error(e: &anyhow::Error) -> String {
    let msg = format!("{e:#}");
    if msg.contains("sınırına") {
        t("Kişisel veri sınırına ulaşıldı (en çok 20.000 şarkı)").to_string()
    } else {
        t("Kaydedilemedi").to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tag_chips_mark_the_selected_case_insensitively() {
        let counts = vec![
            TagCount {
                label: "Rock".into(),
                count: 2,
            },
            TagCount {
                label: "gece".into(),
                count: 1,
            },
        ];
        let rows = tag_rows(&counts, &["rock".to_string()]);
        assert!(rows[0].selected && !rows[1].selected);
        assert_eq!(rows[0].count, 2);
        assert!(tag_rows(&counts, &[]).iter().all(|r| !r.selected));
    }

    #[test]
    fn note_tip_is_what_rows_show() {
        assert_eq!(personal::note_tip("a\nb"), "a");
    }
}
