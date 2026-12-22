//! Liste araçları: tekrarları bul, liste geçmişi, listelerle işlem, geçmişten liste ve
//! "Kaldığın yerden devam et" çipi. Hepsi liste menüsünden (⋯ ya da kenar çubuğu sağ tık)
//! istenince açılır; hiçbiri kendiliğinden bir şey göstermez (çip yalnız hatırlanan bir yer
//! varken görünür).
//!
//! Seçim iletişim kutuları tek `DialogState.rows` modelini kullanır; satır işaretleri
//! arayüz modelinde durur, onayda oradan okunur (`checked_rows`).

use flowy_store::{
    DuplicateScan, EntryRef, HistoryRange, SetOp, SnapshotInfo, SnapshotReason, format_local,
    local_utc_offset_min, unix_now_ms,
};

use super::*;
use crate::DialogRow;

/// Tekrar listesindeki satırın anlamı (modelle aynı sırada).
pub(super) enum DupRow {
    Header,
    /// `row`: satırın konumu ve kimliği (kaldırma satırı kimliğiyle bulur).
    Entry {
        group: usize,
        row: EntryRef,
    },
}

/// Seçim iletişim kutularının bağlamı.
pub(super) enum ToolDialog {
    /// Tekrarlar: işaretli satır listede kalır, işaretsiz kaldırılır.
    Duplicates {
        id: i64,
        scan: DuplicateScan,
        rows: Vec<DupRow>,
    },
    /// Liste geçmişi: satır `i` = `snapshots[i]`.
    History {
        id: i64,
        snapshots: Vec<SnapshotInfo>,
    },
    /// Listelerle işlem, adım 1: ikinci liste.
    SetList {
        a: i64,
        a_name: String,
        others: Vec<(i64, String)>,
    },
    /// Listelerle işlem, adım 2: işlem.
    SetOp {
        a: i64,
        a_name: String,
        b: i64,
        b_name: String,
    },
    /// Geçmişten liste: aralık.
    HistoryRange,
}

fn row(label: impl Into<String>, detail: impl Into<String>, checked: bool) -> DialogRow {
    DialogRow {
        label: crate::pages::ui_text(&label.into()),
        detail: crate::pages::ui_text(&detail.into()),
        checked,
        header: false,
    }
}

fn header(label: impl Into<String>) -> DialogRow {
    DialogRow {
        label: crate::pages::ui_text(&label.into()),
        detail: SharedString::new(),
        checked: false,
        header: true,
    }
}

/// Satır başına işaret durumu (arayüz modelinden).
fn checked_rows(ui: &AppWindow) -> Vec<bool> {
    let rows = ui.global::<DialogState>().get_rows();
    (0..rows.row_count())
        .map(|i| rows.row_data(i).is_some_and(|r| r.checked && !r.header))
        .collect()
}

fn dur_text(ms: Option<u64>) -> Option<String> {
    ms.filter(|&d| d > 0)
        .map(|d| crate::bridge::format_ms(d).to_string())
}

fn dup_body(removing: usize) -> String {
    tn(
        "{n} şarkı kaldırılacak. Her grupta işaretli olan kalır. Kaldırma geri alınabilir.",
        removing,
    )
}

fn reason_label(reason: SnapshotReason) -> &'static str {
    match reason {
        SnapshotReason::BulkAdd => t("Toplu ekleme öncesi"),
        SnapshotReason::MultiRemove => t("Toplu silme öncesi"),
        SnapshotReason::Duplicates => t("Tekrar temizliği öncesi"),
        SnapshotReason::Restore => t("Geri yüklemeden önceki hâl"),
        SnapshotReason::Daily => t("Günlük kayıt"),
        SnapshotReason::RemoteEdit => t("Telefon düzenlemesi öncesi"),
    }
}

/// Seçilen listeden önce kaç karakter ad kalır: liste adları uzun olabilir.
fn short(name: &str) -> String {
    crate::pages::safe_text(name, 40)
}

/// Tekrar kutusunun satırları: her grup için bir başlık, ardından kopyalar. Varsayılan:
/// gruptaki ilk kopya işaretli (kalır), diğerleri işaretsiz (kaldırılır).
/// Depo işçisinde hazırlanır (büyük listede arayüzü bekletmez); sıra numarası tek geçişte
/// kurulan konum → sıra eşlemesinden okunur.
fn duplicate_rows(scan: &DuplicateScan) -> (Vec<DialogRow>, Vec<DupRow>) {
    let rank_of: std::collections::HashMap<i64, usize> = scan
        .rows
        .iter()
        .enumerate()
        .map(|(i, r)| (r.position, i + 1))
        .collect();
    let mut model = Vec::new();
    let mut map = Vec::new();
    for (g, group) in scan.groups.iter().enumerate() {
        let first = &group.entries[0].track;
        let line = first.artist_line();
        let title = if line.is_empty() {
            first.title.clone()
        } else {
            format!("{} · {}", first.title, line)
        };
        model.push(header(title));
        map.push(DupRow::Header);
        for (k, e) in group.entries.iter().enumerate() {
            let rank = rank_of.get(&e.position).copied().unwrap_or(0);
            let mut detail = vec![tf("Listede {n}. sırada", &[("n", &rank)])];
            detail.extend(dur_text(e.track.duration_ms));
            detail.extend(e.track.album.as_ref().map(|a| a.name.clone()));
            model.push(row(e.track.title.clone(), detail.join(" · "), k == 0));
            map.push(DupRow::Entry {
                group: g,
                row: EntryRef {
                    position: e.position,
                    entry_uid: e.entry_uid.clone().unwrap_or_default(),
                },
            });
        }
    }
    (model, map)
}

/// İşaretsiz kopyaların liste konumları (kaldırılacaklar).
fn removals(map: &[DupRow], checked: &[bool]) -> Vec<EntryRef> {
    map.iter()
        .zip(checked)
        .filter_map(|(m, &keep)| match m {
            DupRow::Entry { row, .. } if !keep => Some(row.clone()),
            _ => None,
        })
        .collect()
}

/// Gruptaki işaretli kopya sayısı.
fn kept_in_group(map: &[DupRow], checked: &[bool], group: usize) -> usize {
    map.iter()
        .zip(checked)
        .filter(|(m, keep)| **keep && matches!(m, DupRow::Entry { group: g, .. } if *g == group))
        .count()
}

/// Listelerle işlem sonucu: `(birinci liste, ikinci liste, işlem, yeni listenin adı)`.
fn set_choice(pick: usize, a: (i64, &str), b: (i64, &str)) -> (i64, i64, SetOp, String) {
    let (sa, sb) = (short(a.1), short(b.1));
    let (first, second, op, name) = match pick {
        0 => (a.0, b.0, SetOp::Union, format!("{sa} + {sb}")),
        1 => (a.0, b.0, SetOp::Intersection, format!("{sa} ∩ {sb}")),
        2 => (a.0, b.0, SetOp::Difference, format!("{sa} − {sb}")),
        _ => (b.0, a.0, SetOp::Difference, format!("{sb} − {sa}")),
    };
    (first, second, op, clean_name(&name).unwrap_or(name))
}

impl PagesCtl {
    fn set_dialog_rows(&self, rows: Vec<DialogRow>, single: bool) {
        if let Some(ui) = self.ui() {
            let d = ui.global::<DialogState>();
            d.set_rows_single(single);
            d.set_rows(vec_model(rows));
        }
    }

    // --- Tekrarları bul ---

    pub(super) fn open_duplicates_dialog(&mut self, id: i64) {
        self.store(move |st| match st.duplicate_scan(id) {
            Ok(scan) => {
                let (model, map) = duplicate_rows(&scan);
                post_pages(move |p| p.show_duplicates(id, scan, model, map));
            }
            Err(e) => {
                warn(format!("tekrarlar aranamadı: {e:#}"));
                toast(t("Tekrarlar aranamadı"));
            }
        });
    }

    fn show_duplicates(
        &mut self,
        id: i64,
        scan: DuplicateScan,
        model: Vec<DialogRow>,
        map: Vec<DupRow>,
    ) {
        if scan.groups.is_empty() {
            toast(t("Yinelenen şarkı bulunamadı"));
            return;
        }
        let removing = removals(&map, &model.iter().map(|r| r.checked).collect::<Vec<_>>()).len();
        self.open_dialog(
            DialogCtx::Tool(ToolDialog::Duplicates {
                id,
                scan,
                rows: map,
            }),
            t("Yinelenen şarkılar"),
            &dup_body(removing),
            false,
            "",
            t("Seçilmeyenleri kaldır"),
            true,
        );
        self.set_dialog_rows(model, false);
    }

    // --- Liste geçmişi ---

    pub(super) fn open_history_dialog(&mut self, id: i64) {
        self.store(move |st| match st.playlist_snapshots(id) {
            Ok(snapshots) => post_pages(move |p| p.show_history(id, snapshots)),
            Err(e) => {
                warn(format!("liste geçmişi okunamadı: {e:#}"));
                toast(t("Liste geçmişi okunamadı"));
            }
        });
    }

    fn show_history(&mut self, id: i64, snapshots: Vec<SnapshotInfo>) {
        if snapshots.is_empty() {
            toast(t("Bu listenin kayıtlı geçmişi yok"));
            return;
        }
        let offset = local_utc_offset_min();
        let model = snapshots
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let when = format_local(s.taken_at.saturating_mul(1000), offset);
                let label = format!("{when} · {}", tn("{n} şarkı", s.track_count));
                let detail = format!("+{} / −{} · {}", s.added, s.removed, reason_label(s.reason));
                row(label, detail, i == 0)
            })
            .collect();
        self.open_dialog(
            DialogCtx::Tool(ToolDialog::History { id, snapshots }),
            t("Liste geçmişi"),
            t("Bir kayıt seç. “+” geri gelecek, “−” listeden çıkacak şarkı sayısıdır. Geri yüklemeden önce şimdiki hâl de kaydedilir."),
            false,
            "",
            t("Geri yükle"),
            false,
        );
        self.set_dialog_rows(model, true);
    }

    fn restore_snapshot(&mut self, id: i64, snapshot: i64, allow_undo: bool) {
        self.store(move |st| match st.restore_playlist_snapshot(id, snapshot) {
            Ok((_, before)) => post_pages(move |p| {
                p.refresh_playlist_after_edit(id);
                match before.filter(|_| allow_undo) {
                    Some(before) => with_shell(|sh| {
                        sh.show_undo_toast(t("Liste geri yüklendi"), move || {
                            post_pages(move |p| p.restore_snapshot(id, before, false));
                        })
                    }),
                    None => toast(t("Liste geri yüklendi")),
                }
            }),
            Err(e) => {
                warn(format!("liste geri yüklenemedi: {e:#}"));
                toast(t("Liste geri yüklenemedi"));
            }
        });
    }

    // --- Listelerle işlem ---

    pub(super) fn open_set_dialog(&mut self, id: i64, name: String) {
        self.store(move |st| {
            let others: Vec<(i64, String, u32)> = st
                .playlists_sorted(flowy_store::LibrarySort::Alphabetical)
                .unwrap_or_default()
                .into_iter()
                .filter(|p| p.id != id)
                .map(|p| (p.id, p.name, p.track_count))
                .collect();
            post_pages(move |p| p.show_set_list(id, name, others));
        });
    }

    fn show_set_list(&mut self, a: i64, a_name: String, others: Vec<(i64, String, u32)>) {
        if others.is_empty() {
            toast(t("İşlem için başka bir liste yok"));
            return;
        }
        let model = others
            .iter()
            .enumerate()
            .map(|(i, (_, name, n))| row(name.clone(), tn("{n} şarkı", *n as usize), i == 0))
            .collect();
        let body = tf(
            "“{name}” ile birlikte işlem yapılacak listeyi seç. İki liste de olduğu gibi kalır; sonuç yeni bir liste olur.",
            &[("name", &short(&a_name))],
        );
        self.open_dialog(
            DialogCtx::Tool(ToolDialog::SetList {
                a,
                a_name,
                others: others.into_iter().map(|(id, n, _)| (id, n)).collect(),
            }),
            t("Listelerle işlem"),
            &body,
            false,
            "",
            t("Devam"),
            false,
        );
        self.set_dialog_rows(model, true);
    }

    fn show_set_op(&mut self, a: i64, a_name: String, b: i64, b_name: String) {
        let (sa, sb) = (short(&a_name), short(&b_name));
        let model = vec![
            row(
                t("Birleştir"),
                tf(
                    "“{a}” ve “{b}” içindeki tüm şarkılar, her biri bir kez",
                    &[("a", &sa), ("b", &sb)],
                ),
                true,
            ),
            row(
                t("Ortak olanlar"),
                t("İki listede de bulunan şarkılar"),
                false,
            ),
            row(
                tf("Yalnız “{a}” içinde olanlar", &[("a", &sa)]),
                tf(
                    "“{a}” listesinden “{b}” içindekiler çıkarılır",
                    &[("a", &sa), ("b", &sb)],
                ),
                false,
            ),
            row(
                tf("Yalnız “{b}” içinde olanlar", &[("b", &sb)]),
                tf(
                    "“{b}” listesinden “{a}” içindekiler çıkarılır",
                    &[("a", &sa), ("b", &sb)],
                ),
                false,
            ),
        ];
        self.open_dialog(
            DialogCtx::Tool(ToolDialog::SetOp {
                a,
                a_name,
                b,
                b_name,
            }),
            t("Ne yapılsın?"),
            t("Aynı şarkı ya da aynı ad, sanatçı ve süreye sahip şarkılar tek sayılır."),
            false,
            "",
            t("Liste oluştur"),
            false,
        );
        self.set_dialog_rows(model, true);
    }

    fn run_set_operation(&mut self, a: i64, b: i64, op: SetOp, name: String) {
        self.store(
            move |st| match st.create_playlist_from_sets(a, b, op, &name) {
                Ok(Some((id, n))) => post_pages(move |p| p.tool_list_created(id, &name, n)),
                Ok(None) => toast(t("Sonuç boş: oluşturulacak şarkı yok")),
                Err(e) => {
                    warn(format!("liste işlemi başarısız: {e:#}"));
                    toast(t("Liste oluşturulamadı"));
                }
            },
        );
    }

    /// Yeni listeyi kitaplığa işler ve açar.
    fn tool_list_created(&mut self, id: i64, name: &str, count: usize) {
        toast_owned(tf(
            "“{name}” oluşturuldu: {n} şarkı",
            &[("name", &short(name)), ("n", &count)],
        ));
        self.reload_library_and_sidebar();
        self.navigate(Page::Playlist, &local_route(id));
    }

    // --- Geçmişten liste ---

    pub(super) fn open_history_range_dialog(&mut self) {
        let model = vec![
            row(t("Bugün"), t("Bugün dinlediğin şarkılar"), false),
            row(t("Bu hafta"), t("Pazartesiden beri dinlediklerin"), true),
            row(t("Bu ay"), t("Ayın başından beri dinlediklerin"), false),
            row(t("Son 30 gün"), t("Son 30 günde dinlediklerin"), false),
        ];
        self.open_dialog(
            DialogCtx::Tool(ToolDialog::HistoryRange),
            t("Geçmişten liste oluştur"),
            t("Seçtiğin aralıkta dinlediğin şarkılar, ilk dinlediğin sırayla ve her biri bir kez yeni bir listeye eklenir."),
            false,
            "",
            t("Liste oluştur"),
            false,
        );
        self.set_dialog_rows(model, true);
    }

    fn run_history_list(&mut self, range: HistoryRange) {
        let title = match range {
            HistoryRange::Today => t("Bugün dinlediklerim"),
            HistoryRange::ThisWeek => t("Bu hafta dinlediklerim"),
            HistoryRange::ThisMonth => t("Bu ay dinlediklerim"),
            HistoryRange::Last30Days => t("Son 30 gün dinlediklerim"),
        };
        let now = unix_now_ms();
        let offset = local_utc_offset_min();
        let day = format_local(now, offset);
        let list_name = format!("{title} · {}", day.get(..10).unwrap_or(&day));
        self.store(move |st| {
            match st.create_playlist_from_history(&list_name, range, now, offset) {
                Ok(Some((id, n))) => post_pages(move |p| p.tool_list_created(id, &list_name, n)),
                Ok(None) => toast(t("Bu aralıkta dinleme kaydı yok")),
                Err(e) => {
                    warn(format!("geçmişten liste oluşturulamadı: {e:#}"));
                    toast(t("Liste oluşturulamadı"));
                }
            }
        });
    }

    // --- Ortak iletişim kutusu akışı ---

    /// Satıra basıldı (`DialogState.toggle-row`).
    pub(super) fn dialog_toggle_row(&mut self, index: i32) {
        let Some(DialogCtx::Tool(tool)) = &self.dialog else {
            return;
        };
        let Some(ui) = self.ui() else { return };
        let d = ui.global::<DialogState>();
        let rows = d.get_rows();
        let Ok(i) = usize::try_from(index) else {
            return;
        };
        let Some(mut clicked) = rows.row_data(i) else {
            return;
        };
        if clicked.header {
            return;
        }
        if d.get_rows_single() {
            for k in 0..rows.row_count() {
                if let Some(mut r) = rows.row_data(k)
                    && r.checked != (k == i)
                {
                    r.checked = k == i;
                    rows.set_row_data(k, r);
                }
            }
            return;
        }
        if let ToolDialog::Duplicates { rows: map, .. } = tool {
            let Some(DupRow::Entry { group, .. }) = map.get(i) else {
                return;
            };
            if clicked.checked {
                // Her gruptan en az biri kalmalı.
                let flags = checked_rows(&ui);
                if kept_in_group(map, &flags, *group) <= 1 {
                    toast(t("Her gruptan en az bir şarkı kalmalı"));
                    return;
                }
            }
            clicked.checked = !clicked.checked;
            rows.set_row_data(i, clicked);
            let removing = removals(map, &checked_rows(&ui)).len();
            d.set_body(crate::pages::safe_text(&dup_body(removing), 600).into());
        }
    }

    /// Seçim iletişim kutusunda onay. Kutu açık kalacaksa bağlam geri konur.
    pub(super) fn tool_dialog_confirm(&mut self, tool: ToolDialog) {
        let checked = self.ui().map(|ui| checked_rows(&ui)).unwrap_or_default();
        let picked = checked.iter().position(|&c| c);
        match tool {
            ToolDialog::Duplicates { id, scan, rows } => {
                let remove = removals(&rows, &checked);
                self.dialog_close();
                self.remove_duplicate_rows(id, remove, scan.rows);
            }
            ToolDialog::History { id, snapshots } => {
                let Some(snap) = picked.and_then(|i| snapshots.get(i)).map(|s| s.id) else {
                    self.dialog = Some(DialogCtx::Tool(ToolDialog::History { id, snapshots }));
                    return;
                };
                self.dialog_close();
                self.restore_snapshot(id, snap, true);
            }
            ToolDialog::SetList { a, a_name, others } => {
                let Some((b, b_name)) = picked.and_then(|i| others.get(i)).cloned() else {
                    self.dialog = Some(DialogCtx::Tool(ToolDialog::SetList { a, a_name, others }));
                    return;
                };
                // Sonraki adım aynı kutuda açılır (kapatıp yeniden açmak yanıp söner).
                self.dialog_close();
                self.show_set_op(a, a_name, b, b_name);
            }
            ToolDialog::SetOp {
                a,
                a_name,
                b,
                b_name,
            } => {
                let Some(pick) = picked else {
                    self.dialog = Some(DialogCtx::Tool(ToolDialog::SetOp {
                        a,
                        a_name,
                        b,
                        b_name,
                    }));
                    return;
                };
                self.dialog_close();
                let (first, second, op, name) = set_choice(pick, (a, &a_name), (b, &b_name));
                self.run_set_operation(first, second, op, name);
            }
            ToolDialog::HistoryRange => {
                let range = HistoryRange::ALL[picked.unwrap_or(1).min(HistoryRange::ALL.len() - 1)];
                self.dialog_close();
                self.run_history_list(range);
            }
        }
    }

    /// Seçilmeyen kopyaları tek işlemde kaldırır (önce liste geçmişine kaydedilir); geri
    /// alma çubuğu satırları yerlerine koyar.
    fn remove_duplicate_rows(&self, id: i64, rows: Vec<EntryRef>, expected: Vec<EntryRef>) {
        if rows.is_empty() {
            return;
        }
        self.store(
            move |st| match st.remove_duplicate_entries(id, &rows, &expected) {
                Ok(entries) => post_pages(move |p| {
                    let count = entries.len();
                    p.refresh_playlist_after_edit(id);
                    with_shell(|sh| {
                        sh.show_undo_toast(
                            &tn("{n} şarkı listeden çıkarıldı", count),
                            move || {
                                post_pages(move |p| p.restore_playlist_rows(id, entries));
                            },
                        )
                    });
                }),
                Err(err) => {
                    warn(format!("tekrarlar kaldırılamadı: {err:#}"));
                    list_edit_toast(&err, t("Şarkılar listeden çıkarılamadı"));
                    post_pages(move |p| p.refresh_playlist_after_edit(id));
                }
            },
        );
    }

    // --- Kaldığın yerden devam et ---

    /// Çalan şarkı bir yerel listeden geldiyse (30+ şarkılı) yeri saklanır.
    pub(super) fn remember_resume_point(&self, track: &Track, source: Option<&QueueSource>) {
        let Some(QueueSource::Playlist(key)) = source else {
            return;
        };
        let Some(n) = flowy_core::local_playlist_id(key) else {
            return;
        };
        let track = track.clone();
        self.store(move |st| {
            if !st.get::<bool>(crate::keys::PLAYLIST_RESUME).unwrap_or(true) {
                return;
            }
            match st.remember_resume(n, &track) {
                Ok(_) => post_pages(move |p| {
                    if p.local_playlist_id() == Some(n) {
                        p.load_resume_chip(n);
                    }
                }),
                Err(e) => warn(format!("liste yeri saklanamadı: {e:#}")),
            }
        });
    }

    /// Açık yerel liste için çipi okur ve gösterir ya da gizler.
    pub(super) fn load_resume_chip(&mut self, id: i64) {
        self.store(move |st| {
            let enabled = st.get::<bool>(crate::keys::PLAYLIST_RESUME).unwrap_or(true);
            let point = if enabled {
                st.resume_point(id).ok().flatten()
            } else {
                None
            };
            post_pages(move |p| p.resume_chip_ready(id, point.map(|r| r.track)));
        });
    }

    fn resume_chip_ready(&mut self, id: i64, track: Option<Track>) {
        if self.local_playlist_id() != Some(id) {
            return;
        }
        // Zaten bu listeden çalıyorsa çipe gerek yok.
        let playing_here = self.now_state != PlaybackState::Stopped
            && matches!(&self.now_source, Some(QueueSource::Playlist(k))
                if flowy_core::local_playlist_id(k) == Some(id));
        let track = track.filter(|_| !playing_here);
        let label = track.as_ref().map(|t| {
            tf(
                "Kaldığın yerden devam et: {title}",
                &[("title", &crate::pages::safe_text(&t.title, 40))],
            )
        });
        self.resume_track = track;
        if let Some(ui) = self.ui() {
            ui.global::<DetailState>()
                .set_resume_label(crate::pages::ui_text(&label.unwrap_or_default()));
        }
    }

    pub(super) fn hide_resume_chip(&mut self) {
        self.resume_track = None;
        if let Some(ui) = self.ui() {
            ui.global::<DetailState>()
                .set_resume_label(SharedString::new());
        }
    }

    /// Çipe basıldı: listeyi hatırlanan şarkıdan başlatır.
    pub(super) fn resume_playlist(&mut self) {
        let Some(track) = self.resume_track.clone() else {
            return;
        };
        let key = track_key(&track);
        let index = self
            .lists
            .get("detail")
            .and_then(|v| v.iter().position(|t| track_key(t) == key));
        match index {
            Some(i) => {
                self.hide_resume_chip();
                self.play_list("detail", i, None);
            }
            None => {
                self.hide_resume_chip();
                toast(t("Şarkı artık listede değil"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use flowy_plugin_api::ArtistRef;
    use flowy_store::{PlaylistEntry, find_duplicate_groups};

    use super::*;

    fn entry(position: i64, id: &str, title: &str) -> PlaylistEntry {
        PlaylistEntry {
            position,
            track: Track {
                provider: "ytmusic".into(),
                id: id.into(),
                title: title.into(),
                artists: vec![ArtistRef {
                    id: None,
                    name: "Sanatçı".into(),
                }],
                album: None,
                duration_ms: Some(200_000),
                thumbnails: vec![],
                explicit: false,
                view_count: None,
            },
            added_at: None,
            entry_uid: None,
        }
    }

    fn scan(entries: Vec<PlaylistEntry>) -> DuplicateScan {
        DuplicateScan {
            rows: entries
                .iter()
                .map(|e| EntryRef {
                    position: e.position,
                    entry_uid: e.entry_uid.clone().unwrap_or_default(),
                })
                .collect(),
            groups: find_duplicate_groups(&entries),
        }
    }

    #[test]
    fn duplicate_rows_have_a_header_per_group_and_keep_the_first_copy() {
        let s = scan(vec![
            entry(0, "a", "Bir"),
            entry(5, "b", "İki"),
            entry(9, "a", "Bir"),
            entry(12, "b", "İki"),
            entry(20, "a", "Bir"),
            entry(30, "c", "Üç"),
        ]);
        let (rows, map) = duplicate_rows(&s);
        assert_eq!(rows.len(), map.len());
        let kinds: Vec<_> = rows.iter().map(|r| (r.header, r.checked)).collect();
        assert_eq!(
            kinds,
            [
                (true, false),
                (false, true),
                (false, false),
                (false, false),
                (true, false),
                (false, true),
                (false, false),
            ]
        );
        // The detail names the place in the list (1-based): "a" sits at 1st, 3rd and 5th.
        assert!(rows[1].detail.contains('1') && rows[3].detail.contains('5'));
        let checked: Vec<bool> = rows.iter().map(|r| r.checked).collect();
        let gone: Vec<i64> = removals(&map, &checked)
            .iter()
            .map(|r| r.position)
            .collect();
        assert_eq!(gone, [9, 20, 12]);
    }

    #[test]
    fn unchecking_is_refused_for_the_last_kept_copy_of_a_group() {
        let s = scan(vec![
            entry(0, "a", "Bir"),
            entry(1, "a", "Bir"),
            entry(2, "b", "İki"),
            entry(3, "b", "İki"),
        ]);
        let (rows, map) = duplicate_rows(&s);
        let mut checked: Vec<bool> = rows.iter().map(|r| r.checked).collect();
        assert_eq!(kept_in_group(&map, &checked, 0), 1);
        assert_eq!(kept_in_group(&map, &checked, 1), 1);
        // Keeping both copies of group 0 leaves only group 1's removal.
        checked[2] = true;
        assert_eq!(kept_in_group(&map, &checked, 0), 2);
        let gone: Vec<i64> = removals(&map, &checked)
            .iter()
            .map(|r| r.position)
            .collect();
        assert_eq!(gone, [3]);
    }

    #[test]
    fn set_choices_name_the_new_list_and_pick_the_direction() {
        let (first, second, op, name) = set_choice(0, (1, "Yol"), (2, "Spor"));
        assert_eq!((first, second, op), (1, 2, SetOp::Union));
        assert_eq!(name, "Yol + Spor");
        let (_, _, op, name) = set_choice(1, (1, "Yol"), (2, "Spor"));
        assert_eq!((op, name.as_str()), (SetOp::Intersection, "Yol ∩ Spor"));
        let (first, second, op, name) = set_choice(2, (1, "Yol"), (2, "Spor"));
        assert_eq!((first, second, op), (1, 2, SetOp::Difference));
        assert_eq!(name, "Yol − Spor");
        // Last choice reverses the operands: only what "Spor" has and "Yol" lacks.
        let (first, second, op, name) = set_choice(3, (1, "Yol"), (2, "Spor"));
        assert_eq!((first, second, op), (2, 1, SetOp::Difference));
        assert_eq!(name, "Spor − Yol");
    }

    #[test]
    fn history_ranges_match_the_dialog_rows() {
        // The dialog lists today, week, month and 30 days in this order.
        assert_eq!(
            HistoryRange::ALL,
            [
                HistoryRange::Today,
                HistoryRange::ThisWeek,
                HistoryRange::ThisMonth,
                HistoryRange::Last30Days,
            ]
        );
    }
}
